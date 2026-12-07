# Research: remote emulators and simulators

- **Status:** decided as D53 on 2026-12-05 (§11); the phased plan is [`remote-devices-plan.md`](remote-devices-plan.md), which records where the decision differs from this note's proposals.
- **Date:** 2026-12-04
- **Question:** can people connect their own servers to Jidr, such as a Linux x86_64 box running emulators under KVM or a Mac mini running emulators and iOS simulators, and use those devices from the desktop app, the CLI and MCP on their laptop as if they were local? How would that fit the daemon, the protocol, security and licensing?

## Summary

- **The protocol already travels well; the side channels don't.** Every user action is a JSON-RPC command, so the CLI's commands, jobs, events, `logcat.follow` and simulator input would work through a forwarded socket today. What breaks is everything that reaches *around* the daemon on the assumption that the client shares its machine: the player and MCP read the emulator's gRPC on `127.0.0.1`, the phone screen and MCP's phone tools run the daemon's `adb` binary, the simulator preview runs `simctl`, and about twenty commands take or write **file paths on the daemon's machine**. §1 lists them all.
- **Transport: ship SSH first.** A `jidr daemon dial` subcommand bridges stdin/stdout to the server's socket, run through the user's own `ssh` (`ssh mini jidr daemon dial`). That's how Docker does `DOCKER_HOST=ssh://`. It reuses keys, `known_hosts`, `ProxyJump` and Tailscale SSH, needs no open port, and adds nothing new to secure. A native TLS listener with pairing can follow for people without SSH. A hosted relay conflicts with D17 and D25 and isn't needed.
- **The wire format doesn't change.** Remote use needs new commands (file transfer, daemon-side screen streams, emulator input and UI dump through the daemon, an adb byte pipe) and optional `hello` fields. All of it is additive at `protocol-v0.1`. The one behaviour change is version matching: a remote server upgrades on its own schedule, so remote connections should require an equal `protocol` version, not an equal release.
- **Screen: the daemon has to encode.** Raw RGBA frames cost 84 MB/s at 400 px (ADR-0001): fine on loopback, impossible over a WAN. The daemon reads frames locally and sends JPEG first (simple, no codec licensing, roughly 5–15 Mbit/s at 400 px and much less when the screen is still), then H.264 (VideoToolbox on a Mac server, openh264 on Linux). WebRTC isn't needed when there is already an authenticated pipe.
- **Devices stay per host.** Each daemon keeps owning its own devices, RAM budget, locks and leases. The clients gain a list of **hosts**; remote devices are named `host/device`, and an unqualified name means the local daemon, as now.
- **Security rule:** adb, the emulator console, emulator gRPC and the simulator runner stay on the server's loopback (observed: they already bind `127.0.0.1` / `::1` only). Only the daemon is reachable, only through SSH or mutually authenticated TLS, and path parameters from remote connections are confined to a transfers folder.
- **Licensing:** all of it lives in Apache-2.0 crates (`jidr-daemon`, `jidr-client`, the CLI, MCP). The GUI only consumes it. No GPL encoder (x264, GPL builds of FFmpeg) may enter an Apache crate, which keeps D18 intact.
- **Recommendation:** phase 1 is remote CLI and MCP over SSH, with file transfer and a server mode; phase 2 is the desktop app (hosts, a JPEG player for emulators, previews for phones and simulators); H.264, adb forwarding and TLS pairing come after. §10 has the phases.

## 1. What assumes "same machine" today

Read from the code on `main` (6f881de). The daemon serves JSON-RPC on a Unix socket with mode `0600`, one daemon per user (`crates/jidr-daemon/src/server.rs`). Everything in this table works locally because the client runs as the same user on the same machine.

| Assumption | Where | Breaks remotely because | Remote fix |
|---|---|---|---|
| The socket is a local path | `jidr-client` `Client::connect(socket)`; `connect_or_spawn` starts the daemon (D4) | There's no socket on the laptop for the server's daemon | A transport (§2). A client never auto-spawns a remote daemon |
| Versions must be equal | `hello` → `daemon_stale`; `--restart-stale` replaces the daemon | The server upgrades separately, and a client can't restart someone's server daemon | Remote connections require an equal `protocol` version (§3) |
| The daemon exits when idle (D4) | `crates/jidr-daemon/src/idle.rs` | A server must stay up with no client | Server mode: no idle exit (§6) |
| The player reads emulator gRPC directly | `device.connect_info` → `127.0.0.1:<grpc_port>` and a token; `crates/jidr-ui/src/player`, `crates/jidr-backend/src/grpc.rs` | The port is on the server's loopback, and raw RGBA is 84–330 MB/s | A daemon-side screen stream (§4) |
| MCP drives emulators directly | `crates/jidr-mcp/src/device.rs`: gRPC for screenshots and touches, the daemon's `adb` path for `ui_dump`, text and keys | Same | New daemon commands for emulator tap, swipe, text and UI dump, as `physical.*` and `simulator.*` already have (§3) |
| The phone screen and phone tools run adb | `physical.connect_info` → `adb_path`; `crates/jidr-ui/src/phones.rs`, MCP, `jidr phone shell` | The adb binary and the phone are on the server | A daemon-side screen stream; `physical.*` commands; an interactive shell through a byte pipe |
| The simulator preview runs `simctl` | `crates/jidr-ui/src/simulators.rs` | `simctl` is on the server | A daemon-side screen stream |
| MCP reads a simulator screenshot from disk | `device.rs` calls `simulator.screenshot {path}`, then `std::fs::read` | The file is on the server | Return the image over the connection |
| Commands read host paths | `file.install {apk}`, `file.push {local}`, `file.flash`, `root.module.install`, `root.cacert.install`, `audio.inject`, `gps.route`, `cache.import`, `simulator.install {app}`, `simulator.push_file`, `add_media`, `trust_cert`, `location_route {file}`, `physical.install` and `physical.push`. The CLI makes them absolute against its own working directory | The daemon opens the path on *its* machine | Upload into a transfers folder, then pass that path (§5) |
| Commands write host paths | `file.pull`, `media.screenshot`, `media.record` (defaults `~/Pictures/Jidr`, `~/Movies/Jidr`), `device.logs`, `physical.pull`, `physical.screenshot` and `record`, `simulator.screenshot`, `record` and `pull_file` | The file lands on the server | Write into the transfers folder, then download (§5) |
| Synced folders watch a host folder | `file.sync.*` (`crates/jidr-daemon/src/sync`) | The folder is on the laptop | A client-side watcher that uploads (phase 3) |
| The simulator runner listens on loopback | `crates/jidr-daemon/src/sim_runner.rs`: `127.0.0.1:<port>`, a token on the first line | Nothing breaks: the daemon is its only client | Keep it that way |

What already works through a forwarded socket, unchanged: every command that takes names and returns JSON, jobs (`jobs.wait`, progress events), `events.subscribe`, `logcat.follow`, `key.press`, all of the simulator input commands (the daemon talks to the runner), `physical.tap`, `swipe`, `key` and `text`, `host.budget`, pools and leases (tied to the connection, so a remote MCP session holds its lease).

**Observed on this Mac** (read-only, `lsof -iTCP -sTCP:LISTEN`, with an emulator another session had started): the adb server listens on `127.0.0.1:5037`, and the emulator's console, adb and gRPC ports listen on `127.0.0.1` and `[::1]` only. Nothing Jidr launches is reachable from the network today, and remote support should keep it that way.

## 2. Transport

### Options

| Option | How | Auth | Ports opened | Effort | Notes |
|---|---|---|---|---|---|
| **A. SSH, stdio bridge** | The client runs `ssh <host> jidr daemon dial`; `dial` connects stdin/stdout to the server's socket, starting the daemon there if needed | SSH keys, `known_hosts` | sshd only | S | Docker's model (`DOCKER_HOST=ssh://user@host`, `docker context`). Works with `ProxyJump`, `~/.ssh/config` aliases, agents and Tailscale SSH. Each extra stream is another `ssh` channel; `ControlMaster` and `ControlPersist` make those cheap |
| A2. SSH socket forward | `ssh -L /tmp/mini.sock:<remote>/daemon.sock` (OpenSSH 6.7 or later) | SSH | sshd only | S | Needs sshd's `AllowStreamLocalForwarding` and the remote socket's path; A hides both |
| **B. TCP and TLS in the daemon** | `jidr server listen --addr …` with rustls; client certificates pinned at pairing | mTLS after pairing with a code | one TCP port | L | For people without SSH (locked-down servers, clients without OpenSSH set up). Designed like adb's wireless pairing: a short-lived code, a pinned fingerprint, revocable per client |
| C. Hosted relay | Both ends dial out to a jidr.ly relay | Accounts | none | XL | Solves NAT, but means running a service with accounts and connection metadata on our servers: against D17 (nothing is sent anywhere) and D25 (no paid tier to fund it). Not recommended |
| D. Overlay network (Tailscale, WireGuard, ZeroTier) | The user's choice | Theirs | — | none | Not Jidr's to ship; A and B both work over it. The docs should say "use Tailscale or a VPN", never "open a port" |
| E. The Unix socket over plain TCP | `socat` and similar | none | one | — | Never: the socket is about as powerful as a shell on the server (§7) |

**Recommendation: A first, B later, D documented, C and E rejected.** A gives authentication, encryption, host-key pinning and NAT traversal (through `ProxyJump` or Tailscale) at no cost, adds no listener to secure, and is what a Linux server and a Mac mini with Remote Login already have. It needs one small subcommand on the server.

Practical notes for A:

- Run the system `ssh` binary rather than linking an SSH library, so the user's config, agent and `known_hosts` just work; Windows 10 and later ship OpenSSH. From the app, run it with `-o BatchMode=yes` and turn its failures into typed errors ("the host key of mini is unknown: run `ssh mini` once in a terminal").
- Use `-o ControlMaster=auto -o ControlPath=<data>/ssh/%C -o ControlPersist=60`, so each stream (§4) opens a channel on one TCP connection instead of doing a new handshake.
- `jidr daemon dial` is a thin byte pump: no parsing, no authentication of its own (SSH did it), and it exits when either side closes. It's also useful locally, in tests.
- Throughput: an SSH channel's flow-control window limits bulk transfers on high-latency links. Screen streams are small enough not to care. Large downloads, such as a 2 GB system image, never cross the link: the server's daemon downloads them from Google itself, as now.

### Pairing for B (later)

- `jidr server pair` prints a one-time code (valid for 5 minutes) and the SHA-256 fingerprint of the server's certificate.
- `jidr remote add mini jidr://mini.local:7444 --code 492-118` runs a password-authenticated key exchange (SPAKE2 or similar) inside TLS, so the code never travels in the clear, then stores the client's key pair and the pinned server fingerprint.
- `jidr server clients` lists paired clients with their last-seen time; `jidr server clients rm <name>` revokes one.
- The listener binds `127.0.0.1` unless `--addr` says otherwise, so a server is never exposed by accident. The docs suggest the Tailscale interface.

## 3. Protocol changes

The rule (AGENTS.md and the protocol file): new commands are additive; any change to the wire format, an existing command's params or result, error codes or event topics needs a changelog row.

| Change | Kind | Why |
|---|---|---|
| A second transport (the SSH stdio bridge) with the same NDJSON JSON-RPC framing | Additive: the "Transport" section gains a paragraph | No byte on the wire changes |
| `hello` params gain optional `remote: true`; the result gains optional `host: {id, name, os, arch, version}` | Additive | Clients learn which machine they're talking to; a stable `id` lets them notice the same server reached two ways |
| On remote connections, `hello` requires an equal `protocol` (`"0.1"`) instead of an equal release, and clients check `commands.list` before using a command | **Behaviour change of `hello`** (no new error code) | A Mac mini on 0.9 must keep serving a laptop on 0.10. Local connections keep strict equality and `--restart-stale` |
| `transfer.upload {name, size, sha256}` → `{id, path, chunk_size}`, `transfer.write {id, offset, data}` (base64, under the 4 MB line limit), `transfer.finish {id}`, `transfer.read {path, offset, len}`, `transfer.list`, `transfer.delete` | Additive | Moves bytes without touching existing commands: upload, then pass the returned server `path` to `file.install` and the others, unchanged (§5) |
| `stream.open {kind, …}` on a fresh connection; once it answers, that connection carries length-prefixed binary frames for the rest of its life | Additive (a new connection-scoped method) | Screen video and byte pipes without base64 and without holding up the NDJSON connection. Over SSH each stream is one more channel |
| Emulator `input.tap`, `input.swipe`, `input.text` and `ui.dump`; `media.screenshot` gains `inline` (return the PNG as base64) | Additive | MCP and the CLI drive emulators through the daemon instead of gRPC and adb, as they already do for phones and simulators |
| `server.*` (status, paired clients, pairing) | Additive | Phase 4 |

Nothing existing changes meaning and no command loses a parameter. One thing to settle: whether path parameters should also accept a `transfer:<id>` form. I recommend not: returning a real server path from `transfer.upload` keeps every existing command and schema as it is.

**Why not proxy the emulator's gRPC through the daemon**, with a `device.connect_info` that returns a tunnelled endpoint? It would let the player stay as it is, but it ships 84 MB/s of RGBA at 400 px, and it hands a remote client the emulator's whole gRPC surface (snapshots, every sensor) outside the daemon's locks and D5's rules. Encoding in the daemon is cheaper on the wire and keeps "every action is a protocol command".

## 4. Screen and input

### Bandwidth

ADR-0001 measured inline RGBA from `streamScreenshot`: **84 MB/s** at 400 px (399×888, 60 fps) and **329 MB/s** at 800 px. A home uplink is 10–50 Mbit/s, so frames must be compressed before they leave the server. The figures below are estimates for the spike to replace with measurements.

| Encoding | Rough cost at 400×888, 30 fps | Latency added | Effort | Licensing |
|---|---|---|---|---|
| Raw RGBA (today's path) | about 340 Mbit/s | none | none | — |
| PNG per frame | tens of Mbit/s, heavy on CPU | 10–30 ms | S | `png` (MIT/Apache-2.0) |
| **JPEG per frame**, newest only | about 5–15 Mbit/s at quality 75, far less when the screen is still (unchanged frames aren't sent) | 2–5 ms | **S** | `jpeg-encoder` or `image` (MIT/Apache-2.0) |
| **H.264** | about 1–3 Mbit/s (scrcpy's default is 8 Mbit/s for a full-resolution phone) | a few ms each to encode and decode in hardware; a keyframe when a viewer joins | M | VideoToolbox on a Mac server (a system framework, already used by D13). On Linux, openh264: the BSD-2 source has no patent coverage, and Cisco's coverage applies only to its separately downloaded binary |
| WebRTC | like H.264, plus congestion control and NAT traversal | a jitter buffer | L | webrtc-rs (MIT/Apache-2.0), plus STUN/TURN to run |

The emulator's own WebRTC module exists in the Linux container builds Google's `android-emulator-container-scripts` use (with Envoy for gRPC-web and a TURN config); the macOS emulator 35.6.11 on this Mac ships no RTC proto in `emulator/lib`. D40 already found WebRTC unnecessary locally. Remotely it would add NAT traversal, which SSH and Tailscale already provide, and a TURN service to run. Not recommended unless Jidr later gets a browser client.

**Recommendation:** the daemon gets a screen-stream producer per device. It reads `streamScreenshot` locally at the size the client asks for (ADR-0001's rules 3 and 4 still apply), keeps only the newest frame, and sends it as JPEG on a `stream.open {kind: "screen", device, width, height, codec: "jpeg"}` connection. H.264 comes later, negotiated in the same `stream.open`. The sender drops a frame whenever the socket hasn't drained the previous one (ADR-0001's rule 5, moved to the sender), so a slow link lowers the frame rate instead of building up latency. Head-of-line blocking on one TCP connection is the main risk; QUIC (`quinn`) is the fallback if that isn't enough.

The same producer serves the other two screens, which move from the client into the daemon:

- **USB phones on the server:** the `adb exec-out screencap` loop (1–3 fps, D46), re-encoded as JPEG. A Mac mini with phones plugged in becomes a small device lab at no extra cost.
- **Simulators:** the `simctl io screenshot` loop (about 0.6 s per frame, D50 research). The spike should check whether `simctl io recordVideo` (H.264 or HEVC) can write to a pipe: if it can, simulators get a real video stream with no private API.

### Latency

Locally, touch to a changed frame on the UI thread takes 13.5 ms (ADR-0001). Remotely, add one network round trip, the encode and decode, and up to one frame interval. On a LAN that stays under about 50 ms; over a 50 ms internet round trip, expect roughly 100–150 ms. That's fine for manual testing, and agents, which work screenshot by screenshot, don't notice.

Input goes the other way on the same stream connection (touches and keys; the player's `streamInputEvent` mapping moves into the daemon) or, for the CLI and MCP, through the new `input.*` commands.

### `-gpu` and headless servers

- **Linux without a GPU (D49):** software rendering. ADR-0001 measured `auto` falling back to software at about 40 fps and twice the emulator's CPU. `swiftshader_indirect`, which CI and D49 use, is deprecated since emulator 36.4.9 in favour of `swiftshader` (developer.android.com's acceleration page), so the server docs should name the current flag. Plan for about 3–6 cores per active emulator; the RAM budget (D42) already limits how many run.
- **Linux with a GPU:** `-gpu host` with `-no-window` on a box with no X server (EGL only) is unverified. Spike item.
- **Mac mini:** `-gpu host` works with `-no-window` (ADR-0001). Whether it still does on a Mac with **no display attached** is unverified; some headless Macs need a display dongle for full GPU features. Spike item.

### iOS simulators on a remote Mac

- Booting simulators and running Jidr's XCTest runner need a GUI session when nobody is logged in. Apple's forums and CI write-ups agree that a LaunchDaemon or a bare SSH session can't reliably drive the Simulator, while a LaunchAgent in the user's Aqua session can. So a Mac server runs `jidr daemon` as a **LaunchAgent, with automatic login** for that account. SSH then only carries the `dial` bridge; the work happens in the agent's session. Gate 0a (2026-12-07) found a daemon started from a bare SSH session did drive simulators while the owner was logged in at the console; the nobody-logged-in case is untested (gate 0b, EC2 Mac).
- The runner keeps listening on the Mac's `127.0.0.1`. Simulator input already goes through `simulator.tap` and the others, so it works remotely as soon as the transport does.
- Builds: Xcode on the laptop can't target a simulator on another Mac. The user builds the simulator `.app` on the laptop (same CPU architecture as the Mac mini, normally arm64), and `jidr sim install` uploads it first. An agent on the laptop does the same.
- Licence: Apple's licence keeps simulators on Apple hardware, which a Mac mini is. Cloud Macs have their own rules (AWS bills an EC2 Mac host for at least 24 hours, citing the macOS licence); Jidr needs nothing special for them.

## 5. Files, adb and logs

**A transfers folder.** Each daemon gets `<data>/transfers/`. Uploads land there; on a remote connection, output paths (`media.screenshot`, `media.record`, `device.logs`, and the `physical.*` and `simulator.*` outputs) default there; and `transfer.read` can read only from there. The client hides it:

- `jidr --host mini install Phone app.apk`: upload (resumable, checked by SHA-256, skipped when the server already has that hash), `file.install {apk: <server path>}`, then delete the upload.
- `jidr --host mini pull Phone /sdcard/Download/log.txt log.txt`: `file.pull` into the transfers folder, `transfer.read`, then write `log.txt` locally. `record`, `phone screenshot` and `sim screenshot` work the same way.
- MCP's `screenshot`: the image comes back inline from the daemon (`media.screenshot {inline: true}`), which also removes the local `std::fs::read` of simulator screenshots.
- Dropping an APK, a zipped simulator `.app`, a flashable zip or a media file on a remote screen uploads it first.
- Uploads expire after 24 hours. `cache` stays per server.

**What never crosses the link:** system images and the emulator (`image.install`, `sdk.install`) download on the server from Google, as now; Xcode and its runtimes are installed on the Mac mini.

**adb forwarding.** People will want `flutter run`, Android Studio or plain `adb` on the laptop to see a remote emulator. Two ways:

| Way | How | For | Against |
|---|---|---|---|
| **Per device** (recommended) | `jidr remote adb mini/Phone` opens `stream.open {kind: "pipe", target: "adb", device}` to the emulator's adb port on the server's loopback, listens on `127.0.0.1:<free port>` locally, and runs `adb connect 127.0.0.1:<port>` | Only that device; works with any IDE; the same pattern as Genymotion's `gmsaas instances adbconnect` and its SSH tunnel to port 5555 | One port per device; the device shows as `127.0.0.1:<port>`, not `emulator-5554` |
| The whole adb server | Forward the server's 5037 (`ADB_SERVER_SOCKET=tcp:localhost:<port>`), as scrcpy's tunnel docs describe | Every emulator and phone, with their own serials | Clashes with the laptop's own adb server; exposes everything at once; adb's client protocol is unauthenticated |

`jidr phone shell`, and a shell on a remote emulator, use the same pipe kind, so the CLI no longer needs a local adb.

**Logs.** `logcat.follow`, `logcat.dump`, `simulator.log` and `device.logs` already go over the connection (`device.logs` through the transfers folder).

**Synced folders** need the watcher on the laptop: a sync loop in `jidr-client` that uploads changed files and calls `file.push`, shared by the CLI and the app. Phase 3.

## 6. Hosts, budgets, leases and setup

### How remote devices show up

Each daemon stays the owner of its own devices. Two designs were considered:

| Design | How | For | Against |
|---|---|---|---|
| **Hosts in the clients** (recommended) | `jidr-client` keeps a list of hosts and opens one connection per host. Remote devices are `host/device`; no prefix means local | Ownership doesn't change; no credentials in the local daemon; one host failing doesn't affect others; easy to reason about | The app and MCP merge lists themselves (a helper in `jidr-client`) |
| A federating local daemon | The local daemon connects to remote daemons and re-exports their devices | Clients see one daemon; MCP needs one connection | The local daemon becomes a router holding SSH sessions and keys; locks, jobs and leases get a second owner; much harder to get right |

The host list is a small file in Jidr's data directory (`hosts.json`: `{name, url: "ssh://me@mini" | "jidr://mini:7444", added_at, fingerprint?}`), shared by the CLI, the app and MCP. It's client configuration, not protocol state, like the app's preferences.

- **CLI:** `jidr remote add|ls|rm|test`, a global `--host <name>`, `JIDR_HOST` (like `DOCKER_HOST`), and `host/device` names. `jidr device ls` without `--host` lists only the local daemon, so scripts don't hang on a server that's asleep; `jidr device ls --all-hosts` lists every host, with a column for it.
- **App:** one sidebar section per host (local first), each with its connection state and budget ("Mac mini · connected · 3 of 12 GB"). Settings › Hosts adds, tests and removes hosts. Every string goes through `@tr` / `tr!` (D47).
- **MCP:** `jidr mcp --host mini` serves one host. Multi-host MCP is phase 5: tools take `host/device`, `command_run` gains `host`, and `pool.get` and `simulator_lease` take `host: "any"`.

### RAM budget and leases (D42)

- `host.budget` is already per daemon, so it's per host. The app shows each host's budget, and `resource_exhausted` keeps its meaning.
- Placing an agent's device is a client decision: ask each host's `host.budget` and lease where there's room (`pool.get`, `simulator.lease`). Leases stay tied to the connection that made them, with the existing 2-minute grace.
- **Reconnects:** a network drop longer than 2 minutes loses an MCP session's lease today. Proposal: `pool.renew {lease}` and a new `simulator.renew {lease}` re-bind a lease to the calling connection when given the lease id (an unguessable UUID). Additive.
- **Shared servers:** the daemon is per user, so two people with their own accounts on one server get two daemons and two budgets competing for the same RAM. For a first version, a server runs one daemon under one service account, and everyone who can SSH in as that account is equal. Multi-user scheduling is an open question.

### What the user installs on the server

**Linux (x86_64, D49):** unpack the tarball as `docs/cli.md` describes, as the account that will own the devices (a member of the `kvm` group), then:

```bash
jidr server install    # writes ~/.config/systemd/user/jidr.service, enables it, runs `loginctl enable-linger`
jidr server status     # daemon, KVM, SDK, images, budget
```

**Mac mini:**

- Install Jidr.app (or the `jidr` binary from the MCP bundle), turn on Remote Login in System Settings › General › Sharing, set automatic login for the account that owns the devices, and stop the Mac from sleeping.
- `jidr server install` writes `~/Library/LaunchAgents/ly.jidr.daemon.plist` (`RunAtLoad`, `KeepAlive`), so the daemon lives in the GUI session simulators need.
- Xcode, its licence and its runtimes are installed by the user on the Mac mini, as D50 says.

`jidr server install` turns on a daemon setting, `server_mode`: no idle exit (amending D4 for servers only), and remote connections allowed. Without it, `jidr daemon dial` still works, but the daemon may exit when idle and `dial` simply starts it again.

**On the laptop:**

```bash
jidr remote add mini ssh://me@mini.local    # checks ssh and `jidr daemon dial`, shows the server's version, devices and budget
jidr --host mini device ls
jidr --host mini install Pixel app.apk
JIDR_HOST=mini jidr mcp                     # MCP against the Mac mini
```

In the app: Settings › Hosts › Add host, enter `me@mini.local`, and the host's devices appear in the sidebar.

## 7. Security

What remote access grants: full control of every device on that host, plus what the daemon can do as its user. Today, commands with path parameters read and write any file the daemon's user can (`file.push {local}` reads one; `file.pull {local}` and `device.logs {output}` write one), and `physical.shell` runs commands on phones. Over SSH that's no more than the user already has. Over TLS (phase 4) it would make a paired client close to a shell on the server. So:

1. **Only the daemon is reachable.** adb (5037), the emulators' console and adb ports, emulator gRPC and the simulator runner stay on loopback. Jidr never runs `adb -a`, never gives the emulator a non-loopback gRPC address, and never forwards these ports to the network. Everything a client needs from them is a daemon command or a stream the daemon owns.
2. **Authenticated transports only:** SSH, or mTLS after pairing. No unauthenticated TCP mode, not even "for the LAN". Genymotion's Device Image docs say the same about adb (not secured or authenticated; use an SSH tunnel), and Google's emulator container scripts warn that anyone who reaches the port controls the emulator.
3. **Confine paths on remote connections.** A connection that said `remote: true`, or came in over TLS, may only name paths inside the transfers folder; anything else is `usage`. SSH connections are confined too by default, so both transports behave the same, with a server setting to lift it for trusted single-user setups.
4. **Least privilege on the server:** a dedicated unprivileged account in the `kvm` group on Linux; a standard (not admin) account on the Mac mini. Never root: the daemon needs none (D3, D49).
5. **D5 still applies** to remote MCP: destructive commands need `--allow-destructive` or an agent-owned device, on any host.
6. **Audit:** the daemon logs each remote connection's client name, transport and source, and each destructive command it runs.
7. **Limits:** a cap on concurrent screen streams and on upload size per connection, so one client can't starve the host.

## 8. Prior art

All from public documentation, per `docs/clean-room.md`. No Genymotion binaries or traffic were inspected.

| Tool | Remote model | What Jidr can learn | Source |
|---|---|---|---|
| Genymotion Device Image (PaaS) | Devices on a cloud VM; a web UI with a WebRTC player; adb on port 5555 through an SSH tunnel, one local port per device; the docs warn adb isn't secured or authenticated | Per-device adb tunnels; never expose adb | <https://docs.genymotion.com/paas/Access/04_ADB> |
| Genymotion SaaS and `gmsaas` | `gmsaas instances adbconnect <uuid>` bridges a cloud device to a local adb port; an open-source web player SDK shows the screen over WebRTC with STUN/TURN settings | A one-command "connect this device to my adb" | <https://docs.genymotion.com/usage/saas/connect_adb/>, <https://github.com/Genymobile/genymotion-device-web-player> |
| Android Device Streaming (Firebase) | Android Studio connects to physical phones in Google's labs over "ADB over SSL" | Carry adb over an encrypted pipe instead of inventing a device protocol | <https://developer.android.com/studio/run/android-device-streaming> |
| Android Studio device mirroring | Streams a USB phone's screen over adb into the IDE; the docs note the channel to the adb server isn't encrypted | Video, not screenshots, for a usable mirror; adb's channel is plaintext | <https://developer.android.com/studio/run/device> |
| scrcpy | A server on the device encodes H.264, H.265 or AV1 and sends it through an adb tunnel; remote use goes through SSH forwarding of the adb server and scrcpy's port; `--tunnel-host` alone is unencrypted | Encode at the source; SSH for anything off the LAN | <https://github.com/Genymobile/scrcpy/blob/master/doc/tunnels.md> |
| Google's `android-emulator-container-scripts` | The emulator in Docker, gRPC through Envoy (TLS, gRPC-web), the screen over the emulator's WebRTC module, TURN behind firewalls; warns that anyone who reaches the port controls the emulator | A full web stack is heavy; authentication is the whole game | <https://github.com/google/android-emulator-container-scripts> |
| idb (Meta) | `idb_companion` runs on the Mac as a gRPC server (port 10882); the `idb` client elsewhere connects with `idb connect <host> <port>` or `IDB_COMPANION=host:port`, with optional TLS | "Companion on the Mac, client anywhere" is proven for simulators | <https://fbidb.io/docs/architecture>, <https://fbidb.io/docs/commands> |
| Docker | `DOCKER_HOST=ssh://user@host` and `docker context` point the CLI at a remote daemon over SSH; TLS with client certificates is the alternative | The UX proposed for `--host` and `JIDR_HOST` | <https://docs.docker.com/engine/security/protect-access/> |
| Simulators on a headless Mac | Simulator work needs a LaunchAgent in a logged-in session, not a LaunchDaemon or bare SSH | A LaunchAgent plus automatic login on a Mac mini | <https://developer.apple.com/forums/thread/765060> |
| AWS EC2 Mac | Mac minis as cloud hosts, billed for at least 24 hours per Apple's macOS licence | A cloud Mac is a Jidr server like any other | <https://aws.amazon.com/ec2/instance-types/mac/faqs/> |
| adb | `adb -a` makes the server listen on every interface; `-H` and `-P` point a client at another server | What not to do by default | <https://developer.android.com/tools/adb> |

## 9. Licensing (D18)

- Everything above lives in Apache-2.0 crates: the transport and `dial` in `jidr-daemon` and the CLI, the host list and stream clients in `jidr-client`, the encoders in `jidr-daemon` or a new Apache crate. The GUI (GPL-3.0) only calls them, and `cargo xtask license-check` still holds: nothing Apache depends on Slint.
- SSH: the system `ssh` binary, not a linked library. If a library is ever needed, `russh` is Apache-2.0.
- TLS: `rustls` (Apache-2.0, MIT or ISC). QUIC, if ever: `quinn` (MIT/Apache-2.0). WebRTC, if ever: `webrtc-rs` (MIT/Apache-2.0). JPEG: `jpeg-encoder` or `image` (MIT/Apache-2.0).
- H.264: VideoToolbox on macOS servers (already used for D13). On Linux, openh264 built from source is BSD-2 but has no patent coverage; Cisco's prebuilt binary is covered only when the user downloads it separately, can turn it off, and the app shows Cisco's notice (<https://www.openh264.org/BINARY_LICENSE.txt>). **x264 and GPL builds of FFmpeg must not be linked into any Apache crate.** JPEG-only Linux servers avoid the question in phase 2.
- Nothing from Genymotion, Google or Apple is bundled; servers install the SDK and Xcode themselves, as today (D3, D50).

## 10. Recommended architecture and phases

```
laptop                                            server (Linux box or Mac mini)
┌──────────────────────────────┐                  ┌─────────────────────────────────────────┐
│ Jidr.app · jidr · jidr mcp   │                  │ jidr daemon, server mode                │
│          │                   │                  │ (systemd user unit, or a LaunchAgent    │
│ jidr-client + hosts.json     │                  │  with automatic login)                  │
│  ├─ local → daemon.sock      │ ssh mini         │  ├─ JSON-RPC, unchanged                 │
│  └─ mini  → ssh ─────────────┼─────────────────▶│  ├─ transfer.* (transfers folder)       │
│     (ControlMaster: one TCP  │ jidr daemon dial │  ├─ stream.open: screens (JPEG, H.264), │
│      connection, a channel   │                  │  │   adb and shell pipes                │
│      per stream)             │                  │  └─ loopback only: adb 5037, emulator   │
└──────────────────────────────┘                  │      console/adb/gRPC, sim runner       │
                                                  └─────────────────────────────────────────┘
```

| Phase | Scope | Size |
|---|---|---|
| 0. Decision and spike | The D-row below. On a Linux box and a Mac mini: `dial` latency per call over SSH; JPEG and H.264 frame sizes and fps at 400 and 800 px, on a LAN and over a 50 ms link; `-gpu host` on a Mac mini with no display and on a headless Linux box with a GPU; simulators and the XCTest runner from a LaunchAgent after automatic login; `simctl io recordVideo` into a pipe | S |
| 1. CLI and MCP over SSH | `jidr daemon dial`; `hosts.json`, `jidr remote add/ls/rm/test`, `--host`, `JIDR_HOST`, `host/device`; `hello.remote`, `hello.host` and the protocol-version rule for remote connections; `transfer.*` and client-side upload and download for every path parameter; `input.tap/swipe/text`, `ui.dump` and inline screenshots, so MCP's device tools go through the daemon (locally too, which removes MCP's direct gRPC and adb use); path confinement; `server_mode` and `jidr server install/status`; docs (`docs/cli.md`, `docs/mcp.md`, a "Remote hosts" page, the protocol changelog, `skills/`) | M |
| 2. Desktop app | Settings › Hosts; a sidebar section per host with connection state and budget; `stream.open {kind: "screen", codec: "jpeg"}` for the remote player and for phone and simulator previews; input over the stream; drops upload first; translated strings | M–L |
| 3. Better streams and the dev loop | H.264 (VideoToolbox on Mac servers, openh264 on Linux behind a user opt-in) and an adaptive frame rate; `jidr remote adb <host/device>` and remote shells over pipes; client-side synced folders | L |
| 4. Native TLS listener | `jidr server listen`, pairing with a one-time code, pinned certificates, `jidr server clients` and revocation | L |
| 5. Agents across hosts | Multi-host MCP (`host/device` everywhere), `host: "any"` placement by budget, lease re-binding after reconnects | M |

**Decided (D53):** lease re-binding moves into phase 1, H.264 on Linux is dropped, and the spike is split into gates 0a and 0b ([the plan](remote-devices-plan.md)). **Recommendation:** decide phases 0–2 together and ship phase 1 first: it gives agents and CI a remote Mac mini or Linux box almost at once. Phase 2 follows. Phase 3 depends on demand, and phase 4 only happens if people ask for a path without SSH.

## 11. Decision text

> **D53** Remote hosts (2026-12-05, research in `docs/research/remote-devices.md`, plan in `docs/research/remote-devices-plan.md`, #136): Jidr's clients can use devices on the user's own servers, a Linux x86_64 box (D49) or a Mac, each running its own `jidr daemon`, which keeps owning its devices, RAM budget (D42), locks, jobs and leases; one daemon per server, under one service account. Clients keep a list of hosts (`hosts.json` in Jidr's data directory) and name remote devices `host/device` (remote only when the prefix is a known host), or pick a host with `--host` / `JIDR_HOST`; unqualified names stay local. The transport is the user's own `ssh` running `jidr daemon dial` on the server, which marks the connection as remote; no open port, and no hosted relay (D17, D25); a native TLS listener with pairing may follow. Remote connections need an equal protocol version instead of an equal release; local ones stay strict. The wire format is unchanged: remote use adds commands (`transfer.*`, emulator `input.tap/swipe/text` and `ui.dump`, inline screenshots, `simulator.renew`, later `stream.open`), an optional `hello.host`, and `pool.renew` re-binding a lease after a reconnect. MCP drives emulators through these daemon commands on every host instead of the emulator's gRPC and adb. Path parameters on remote connections are confined to the server's transfers folder unless the server lifts it, and the docs recommend an SSH key limited to `jidr daemon dial`. adb, the emulator console and gRPC, and the simulator runner stay on the server's loopback. Servers run `jidr daemon --server` (no idle exit; amends D4 for servers): a systemd user unit on Linux, a LaunchAgent with automatic login on a Mac, since simulators need a GUI session. Screens are encoded on the server: JPEG, then VideoToolbox H.264 on Mac servers; Linux servers stay JPEG. The first release is the CLI and MCP (USB phones on servers included); the desktop app follows. Windows clients come with the Windows app (#50). All of it lives in Apache-2.0 crates (D18).

## 12. Open questions for the maintainer

All answered on 2026-12-05; the answers, and the further questions they raised, are §1 of [the plan](remote-devices-plan.md).

1. **First release:** CLI and MCP only (phase 1), or wait for the app (phase 2)? → Phase 1 ships on its own; the app follows as a feature issue.
2. **Version rule:** is "equal protocol version" acceptable for remote connections, given that `protocol-v0.1` has only grown additively? Or should remote connections also require equal releases (simpler, but every laptop update then needs a server update)? → Equal protocol for remote connections.
3. **Paths over SSH:** confine them by default (the same on every transport; recommended) or trust SSH users fully? → Confined by default, marked by `dial`, with a restricted-key recipe.
4. **Shared servers:** one service account per server (recommended for a first version), or per-user daemons and a shared budget later? → One service account.
5. **H.264 on Linux:** openh264 behind an opt-in with Cisco's binary, or JPEG only on Linux servers? → JPEG only on Linux.
6. **Naming:** `host/device`, `host:device` (which clashes with adb's `127.0.0.1:5555` serials), or `--host` only? → `host/device` plus `--host`.
7. **USB phones on servers:** include remote `physical.*` in phase 1 (nearly free once paths and screens move into the daemon) or later? → In phase 1.
8. **Windows clients:** in scope once #50 ships a Windows app? Windows has OpenSSH built in, so the SSH transport would work there too. → With the Windows app (#50), not ruled out here.

## 13. Draft GitHub issue

> Not posted. For the maintainer to edit and open.

---

**Title:** Remote hosts: use emulators and simulators on your own Linux server or Mac mini

**Labels:** `upcoming feature`

### What

Connect your own servers to Jidr (a Linux x86_64 box running emulators under KVM, or a Mac mini running emulators and iOS simulators) and use their devices from the desktop app, the CLI and MCP on your laptop as if they were local. Research: `docs/research/remote-devices.md`. Proposed decision: D53.

### Why

Emulators and simulators are heavy: a few of them fill a laptop's RAM (D42). A spare Linux box or a Mac mini can run many more, keep agent pools warm all day, and serve a small team. Agents (MCP) and CI get a stable place to run devices, and a Mac mini with phones plugged in becomes a small device lab.

### Proposal

- **Each server runs its own `jidr daemon`**, which keeps owning its devices, RAM budget, locks, jobs and leases. Clients keep a list of hosts (`hosts.json`) and name remote devices `host/device`; unqualified names stay local.
- **Transport: the user's own SSH first.** `ssh <host> jidr daemon dial` bridges to the server's socket, like Docker's `DOCKER_HOST=ssh://`. No open port and no new credentials; works with `~/.ssh/config`, `ProxyJump` and Tailscale. A native TLS listener with pairing codes may come later. No hosted relay (D17, D25).
- **Protocol:** the wire format doesn't change. New commands: `transfer.*` (upload and download through a transfers folder, so `file.install`, `push`, `pull`, `record` and the rest keep their params), `stream.open` (binary streams for screens and adb pipes), and emulator `input.tap/swipe/text` and `ui.dump` (so MCP stops reaching the emulator's gRPC and adb directly). Optional `hello.remote` and `hello.host`. Remote connections require an equal protocol version instead of an equal release.
- **Screens are encoded on the server:** JPEG first (raw frames are 84 MB/s at 400 px, ADR-0001), H.264 later (VideoToolbox on a Mac server, openh264 as an opt-in on Linux). Phone and simulator previews move into the daemon too.
- **Security:** adb, the emulator console and gRPC, and the simulator runner stay on the server's loopback. Only the daemon is reachable, only over SSH or mutual TLS, and path params from remote connections are confined to the transfers folder. A dedicated unprivileged account on the server, never root.
- **Server setup:** `jidr server install` writes a systemd user unit (Linux, with `loginctl enable-linger`) or a LaunchAgent (Mac, with automatic login, because simulators need a GUI session) and turns on server mode (no idle exit; amends D4 for servers).
- **Licensing:** everything in Apache-2.0 crates; the GUI only consumes it. No x264 or GPL FFmpeg in Apache crates (D18).

### Phases

0. Decision and spike: SSH round-trip cost; JPEG and H.264 sizes and fps on a LAN and over a 50 ms link; `-gpu host` on a Mac mini with no display and on a headless Linux GPU box; simulators from a LaunchAgent; `simctl io recordVideo` into a pipe.
1. CLI and MCP over SSH: `jidr daemon dial`, `jidr remote add/ls/rm/test`, `--host` and `JIDR_HOST`, transfers, emulator input through the daemon, path confinement, `jidr server install/status`, docs and skills.
2. Desktop app: Settings › Hosts, a sidebar section per host, the remote player (JPEG stream), phone and simulator previews, uploads on drop.
3. H.264; `jidr remote adb <host/device>` for IDEs and `flutter run`; remote shells; client-side synced folders.
4. A native TLS listener with pairing and revocation.
5. Agents across hosts: multi-host MCP, `host: "any"` placement by RAM budget, leases that survive reconnects.

### Open questions

1. Ship phase 1 (CLI and MCP) on its own, or wait for the app?
2. An equal protocol version for remote connections, or equal releases?
3. Confine paths for SSH users too (recommended), or trust them fully?
4. Shared servers: one service account per server for now?
5. H.264 on Linux through openh264 (Cisco's binary, opt-in), or JPEG only?
6. `host/device` naming, or `--host` only?
7. Remote USB phones (`physical.*`) in phase 1?
8. Windows clients once #50 lands?

---
