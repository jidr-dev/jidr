# Remote devices: gate 0a results

- **Status:** gate 0a **pass**, 2026-12-07. One check didn't fail when it was expected to (the bare SSH session, below). That doesn't block part 3, but the owner should read it.
- **Plan:** [remote-devices-plan.md § 3](remote-devices-plan.md#3-phase-0-the-spike), decisions 19 and 20. Gate 0a ran against the merged code of parts 1 and 2 (#151, #153), not throwaway code: `origin/main` at `120bdc9`, `jidr 0.11.0`, debug builds on both servers.

## Setup

| | Linux server | Mac server | Client |
|---|---|---|---|
| Machine | AWS `m8i.2xlarge`, `eu-central-1`, nested virtualization, 8 vCPU, 30.8 GB | MacBook Pro M1 Pro, 16 GB (Apple Silicon; not an Intel Mac) | the same MacBook |
| OS | Ubuntu 24.04, kernel `7.0.0-1021-aws` | macOS (Darwin 25.6), Xcode 27.1 | |
| `/dev/kvm` | `crw-rw-rw- root kvm`, `ubuntu` in `kvm`, `kvm-ok` passes | — | |
| `jidr` | debug build of `120bdc9` on the box, linked into `/usr/local/bin` (not the release tarball) | debug build of `120bdc9` in a worktree | the Mac's debug build |
| Device | API 33 `google_apis` `x86_64`, installed by `jidr image install 33 --accept-licenses` (the owner accepted the licence for this box), `-gpu swiftshader` (the Linux default), 1080×2400 | API 35 `google_apis` `arm64-v8a` emulator (the macOS default `-gpu host`), and an iPhone 17 Pro simulator on iOS 26.1 | |
| Link | — | `ssh localhost` | to the box over the owner's internet connection: about 55–60 ms per round trip (ICMP is blocked; measured as one `daemon.status` call) |

The Mac server was kept apart from the owner's installed Jidr. Its daemon ran with `JIDR_HOME` set to a test folder. A test key in `~/.ssh/authorized_keys` had a forced command that put the debug `jidr` on `PATH` and set `JIDR_HOME`, then ran `$SSH_ORIGINAL_COMMAND`. The client used `JIDR_SSH` set to a one-line `ssh -i <test key>` wrapper. Everything else was real `ssh` with `ControlMaster`. For the LaunchAgent check, a temporary `~/Library/LaunchAgents/ly.jidr.daemon.plist` ran `jidr daemon run --server` (`RunAtLoad` and `KeepAlive` off). Part 3's `server install` doesn't exist yet. The plist, the key, the test data and the devices were removed afterwards.

Latency and throughput were measured with a small probe (not committed). It speaks the protocol on a connection: `hello`, then 100 to 200 `daemon.status` calls, then a 100 MB upload (`transfer.upload` / `transfer.write` in 1 MiB base64 chunks / `transfer.finish`) and the same file read back with `transfer.read`. It ran over three paths: the daemon socket, `jidr daemon dial` without ssh, and `ssh … jidr daemon dial`. End-to-end times are wall-clock times of the CLI with `--host`.

**Nested virtualization.** The Linux box runs KVM inside an EC2 VM, and the device renders in software. Its boot time, fps and CPU figures are pessimistic compared with bare metal or a server with a GPU. Treat them as an upper bound.

## Results

| Check | Pass | Result |
|---|---|---|
| `/dev/kvm` on the AWS instance; an emulator boots under `jidr` there | boots | **pass**: first cold boot 39 s with `-gpu swiftshader` |
| `dial` over SSH with `ControlMaster`, per-call overhead against a local socket | under 10 ms on a LAN | **pass**: +0.17 ms on the box (loopback ssh), +0.5 ms on the Mac (`ssh localhost`); laptop to AWS is 60 ms per call, about one round trip |
| 100 MB upload with base64 chunks | 10 MB/s or more on a LAN | **pass**: 30.6 MB/s on the box, 14.2 MB/s on the Mac; laptop to AWS 1.0–1.1 MB/s (reported) |
| Mac: daemon from a LaunchAgent, reached over `ssh localhost`; a simulator boots and the runner answers taps | works | **pass**: `dial` kickstarted the agent; simulator create and boot 98 s; taps verified on screen |
| A daemon started from a bare SSH session tries the same | recorded (expected to fail) | **didn't fail**: boot, runner build and taps all worked while the owner was logged in at the console. See below |
| End to end: install an APK, tap, screenshot, pull a file on both servers | works | **pass** on both |

### Linux box

- **Boot:** `device create g0a --image 33`, then `device start` returned in 39 s. `qemu-system-x86_64-headless` ran with `-gpu swiftshader`. On the idle home screen the emulator used 7.6% of one core (10 s sample) and 5.3 GB resident. Launching an app plus a screenshot peaked at about 670% (8 vCPU).
- **Per-call latency** (`daemon.status`, median / p90):

| Path | Median | p90 | Notes |
|---|---|---|---|
| daemon socket | 0.06 ms | 0.07 ms | `hello` 0.5 ms |
| `jidr daemon dial`, no ssh | 0.18 ms | 0.25 ms | `hello` 5.3 ms (spawns `dial`) |
| `ssh localhost … dial`, `ControlMaster` | 0.23 ms | 0.43 ms | first connection (new master) 216 ms |
| the Mac to the box, `ControlMaster` | 60 ms | 66–79 ms | ≈ one round trip; connecting: 1.04 s with a new master, 230–270 ms with a warm one |

- **CLI from the Mac:** `jidr --host box device list` took 1.36 s with a new master and 0.38–0.45 s with a warm one. `ssh box true` over the warm master took 0.13 s.
- **Throughput** (100 MB of random bytes, base64 in 1 MiB chunks):

| Path | Upload | Download |
|---|---|---|
| daemon socket | 32.6 MB/s | 29.5 MB/s |
| `jidr daemon dial`, no ssh | 30.7 MB/s | 32.9 MB/s |
| `ssh localhost … dial` (the LAN stand-in) | **30.6 MB/s** | 31.9 MB/s |
| the Mac to the box, probe (10 MB) | 1.01 MB/s | 0.92 MB/s |
| the Mac to the box, `jidr --host box push g0a r100.bin` (upload and `adb push`) | 100 MB in 90.5 s = **1.10 MB/s** | — |
| the Mac to the box, `jidr --host box pull` (`adb pull` and download) | — | 100 MB in 30.5 s = 3.3 MB/s, byte-identical |
| raw `ssh box 'cat > /dev/null'` (20 MB), for comparison | 2.1 MB/s | — |

  Over the internet, an upload runs at about half the raw ssh rate. Base64 adds a third, and every 1 MiB chunk waits one round trip (60 ms) for its answer before the next is sent. On a LAN neither matters (30 MB/s). Over a WAN, keeping two to four chunks in flight would close most of the gap. That would be a client-side follow-up; no decision changes.
- **End to end** (the Mac's CLI with `--host box`):

| Step | Time | Check |
|---|---|---|
| `install g0a gate0a.apk` (8.5 KB, a manifest-only APK made for the test) | 1.23 s | `pm list packages` shows `ly.jidr.gate0a` |
| `input screen g0a` | 0.73 s | `1080×2400` |
| `input tap g0a 165 1960` | 0.49 s | the Phone app opened (screenshot) |
| `input key g0a home` | 0.51 s | |
| `call media.screenshot {device, path}` (1080×2400 PNG, 1.8 MB, downloaded) | 1.90 s | a real home screen, not black |
| `pull g0a /sdcard/Download/r100.bin` | 30.5 s | `cmp` identical |

### Mac over `ssh localhost`

- **LaunchAgent:** with no daemon running and the plist present, the first `dial` (`jidr remote add mac ssh://localhost`, 1.3 s in total) ran `launchctl kickstart gui/<uid>/ly.jidr.daemon`. launchd started the daemon (`runs = 1`, parent `launchd`). `remote test` reported `macos aarch64`, protocol 0.1, and a budget of 12.0 GB (75% of 16 GB).
- **Per-call latency and throughput:** daemon socket 0.14 ms median (the Mac was busy with other builds, so this is noisy), `dial` without ssh 0.07 ms, `ssh localhost` with `ControlMaster` 0.61 ms median and 1.13 ms p90. 100 MB over `ssh localhost`: **14.2 MB/s** up, 15.5 MB/s down. Over the daemon socket: 27.8 MB/s up.
- **Simulator through the LaunchAgent daemon:** `sim create g0a-sim --type "iPhone 17 Pro" --runtime 26.1 --boot` took 98 s. The first `sim tap` took 95 s: it builds the XCTest runner for this Xcode, then launches it. Later taps took 6.3, 1.7 and 1.1 s. `sim screenshot` took 2.4 s (1206×2622). Taps were checked on screenshots: one opened an app from the home screen, and a tap on Continue moved Fitness to its next page. `sim tap` takes pixels, the same units as `sim tree`'s `FRAME (PX)`. Taps given in points land in the wrong place.
- **Bare SSH session.** The plist was set aside and the daemon stopped, so the next `dial` spawned the daemon itself from the ssh session. `launchctl managername` reports `Background` in that session and `Aqua` in the GUI session. The check was expected to fail, but it worked: `sim boot` took 11–14 s and the runner tap 23 s (relaunching the runner). With the runner cache deleted, the runner build plus a tap took 44 s (`xcodebuild` from the `Background` session). A screenshot confirmed the tap opened Maps. The likely reason: the owner was logged in at the console, so CoreSimulatorService runs in the owner's GUI domain and any session of the same user reaches it over XPC. **Not checked:** the same with nobody logged in (after a reboot without automatic login), the case the LaunchAgent is really for. Gate 0b's EC2 Mac run covers it.
- **End to end** (Android emulator, LaunchAgent daemon): `device start` 32 s; `install` 3.13 s (package listed); `input screen` 0.35 s; `input key home` 0.17 s; `input tap` 0.32 s (the Phone app opened); `media.screenshot` with `max_size: 600` 0.19 s; `push` 100 MB 12.2 s; `pull` 100 MB 8.4 s, byte-identical. On the simulator: tap and screenshot only. `sim install`, `push` and `pull` weren't run (no test `.app` was built).

## What this means for part 3

- **The LaunchAgent stays.** It starts the daemon at login and keeps it alive (R8a). Its stated reason, "a daemon from a bare SSH session can't drive simulators", didn't hold while a user was logged in. Whether it holds with nobody logged in is gate 0b's check. **For the owner:** this doesn't change decision 9 or R8a, but the wording in `docs/research/remote-devices.md` and the future `docs/remote.md` should say "needed when nobody is logged in", not "always needed".
- **`jidr` on `PATH` for a non-interactive ssh.** On this Mac, `ssh localhost 'echo $PATH'` gives `/usr/bin:/bin:/usr/sbin:/sbin`. Homebrew's `/opt/homebrew/bin/jidr` is **not** found by `ssh mac jidr daemon dial` unless `~/.zshenv` adds it. On Ubuntu, `/usr/local/bin` is on that `PATH` (used here); `~/.local/bin` and `~/.cargo/bin` were not checked. R8a's `server install` and `docs/remote.md` should check this, or tell the user how to fix it, and `remote test` already names the failure (`no_jidr`).
- **Xcode moved under a running daemon.** During the run, someone else renamed `/Applications/Xcode-27.1.app` to `Xcode.app`. The running daemon kept the old developer folder: `sim boot` then failed with "cannot run simctl at /Applications/Xcode-27.1.app/…". Just before that, one `sim boot` had answered "booted" while CoreSimulator was shutting the simulator down, and the next `sim tap` saw `shutting_down`. Restarting the daemon fixed it. A long-running `--server` daemon will meet Xcode updates, so it could resolve the developer folder again when `simctl` is missing. That's a follow-up, not a gate failure.
- **WAN uploads** are bounded by one round trip per 1 MiB chunk (above). A follow-up for the client.

## Not verified

- Jidr's Linux release tarball and `jidr server install` (part 3): the box used a debug build linked into `/usr/local/bin`, and its daemon was the auto-started one, not `--server`.
- A real LAN between two machines: loopback ssh on each server stood in for it, and laptop to AWS crossed the internet.
- A daemon with nobody logged in on the Mac, `-gpu host` with no display, and an EC2 Mac (gate 0b).
- fps and Mbit/s of screen streams (gate 0b).
