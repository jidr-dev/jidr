# Remote hosts

Jidr can run its devices on another Mac or Linux machine and drive them from this one over `ssh` (D53). This guide covers how it fits together, setting up a server, adding it on your laptop, using it from the CLI and from an AI agent, and what doesn't work yet. The full list of options is in [cli.md](cli.md#remote-hosts) and [mcp.md](mcp.md#remote-hosts); this page doesn't repeat it.

## How it works

```
laptop: jidr (CLI) or jidr mcp  --ssh-->  server: jidr daemon dial  -->  jidr daemon --server  -->  emulators, simulators
```

The server runs one Jidr daemon that owns its devices. Your laptop never talks to a port on the server: the CLI and `jidr mcp` start `ssh <host> jidr daemon dial`, which bridges the SSH session to the daemon's socket, and the same JSON-RPC protocol the local CLI uses runs over it. Authentication is your own `ssh` key; nothing listens for strangers. A remote connection is confined to the server's transfers folder, and files named on the command line (an APK, a screenshot path) are copied for you. Phase 1 has no Jidr app for hosts yet: it is the CLI and MCP.

## Prerequisites

- A server: a Linux machine with KVM, or a Mac, with `jidr` installed and set up as below. Android emulators need a hypervisor; iOS simulators need a Mac with Xcode.
- A client: your Mac or Linux machine with `jidr` and a working `ssh`. Windows clients are untested.
- `ssh` access from the client to the server with a key (it never asks for a password), and `jidr` on the server's non-interactive `PATH`.
- Both sides on the same release, or close to it; a mismatch fails with a message that says which side to upgrade.

## Setting up a server

A server is a Mac or a Linux machine where `jidr daemon --server` keeps running, so a client can reach it over `ssh` at any time. `jidr server install` sets that up for the current user and never asks for root:

```bash
jidr server install     # write the service, start it now and at every login or boot
jidr server status      # check it (see below)
jidr server uninstall   # stop it and remove the service file
```

The service runs the absolute path of the `jidr` you ran `install` with, so install from the copy you want to keep. If that copy moves, or you upgrade to one at another path, run `jidr server install` again: it rewrites the file and restarts the service. Run again with nothing changed, it says the server is already installed and does nothing. `install` and `uninstall` act on this machine only; they refuse `--host`. Windows can't be a server (`jidr server install` is a usage error there).

### Linux

`install` writes the systemd user unit `~/.config/systemd/user/jidr.service`, runs `systemctl --user enable --now jidr.service` and `loginctl enable-linger`, so the daemon runs at boot without anyone logged in. It warns when your user isn't in the `kvm` group; add it (`sudo usermod -aG kvm $USER`) and log in again, since emulators need KVM. `uninstall` disables the unit and removes the file; it leaves lingering on, because other services of yours may use it (`loginctl disable-linger` turns it off).

<!-- GATE0A: confirm on the Linux AWS box with KVM that the user unit starts at boot with lingering on, that the daemon answers over `ssh <host> jidr daemon dial`, and that an emulator boots; record the instance type and image here -->

### macOS

`install` writes the LaunchAgent `~/Library/LaunchAgents/ly.jidr.daemon.plist` (`RunAtLoad` and `KeepAlive`, so launchd starts the daemon when you log in and restarts it if it stops) and loads it with `launchctl bootstrap gui/<uid>`, where `<uid>` is the owner of your home directory. An agent belongs to a user's GUI session, and that is the point: the iOS simulator and its input runner are meant to be started from that session. `uninstall` runs `launchctl bootout` and removes the plist.

<!-- GATE0A: state here what the gate 0a spike measured: whether a simulator boots and the XCTest runner taps from the LaunchAgent, and what happens from a bare SSH session; do not state either until it is recorded -->

Two Mac settings decide whether the server comes back by itself after a restart, and `install` warns about each:

- **FileVault.** With FileVault on, the Mac waits for a password at the console after a restart before anything else starts, `ssh` included. A server nobody sits at needs FileVault off. Jidr can't turn it off for you.
- **Automatic login.** The agent loads into a GUI session, so a user has to be logged in. Turn on automatic login (System Settings > Users & Groups) for the account that runs the server; it can't be turned on while FileVault is on.

`jidr server status` shows `Warning:` when the daemon has no GUI session.

This setup is untested on a headless Mac until the EC2 Mac check; the steps above follow how launchd and the simulator tools are documented to work, not a run on such a machine.

<!-- GATE0A: replace the paragraph above with the result of the EC2 Mac check (GAPS N10) once it has been run: what worked headless, what needed a console login -->

### How `install` and `dial` work together

Clients reach the server by running `jidr daemon dial` over `ssh`. When a daemon is already running, `dial` connects to it. When none is, it starts one:

- **On a Mac with the LaunchAgent installed**, `dial` asks launchd (`launchctl kickstart gui/<uid>/ly.jidr.daemon`) instead of starting a daemon of its own, so the daemon is the agent's and lives in the GUI session. If launchd refuses, for instance because nobody is logged in so the agent isn't loaded, `dial` fails with launchctl's message and does not start a daemon by itself: one started from the `ssh` session would not be the agent's, and it would hold the socket that the agent then can't use. Log in to the Mac (or turn on automatic login) and connect again.
- **On a Mac without the agent, and on Linux**, `dial` starts an ordinary detached daemon, which is not in server mode and exits when idle. With the Linux service installed and running, `dial` finds the daemon systemd keeps; if `jidr server status` says the daemon isn't in server mode, check `systemctl --user status jidr.service`.

### The `authorized_keys` line

Give each client a key that can only run `jidr daemon dial`. In the server user's `~/.ssh/authorized_keys`:

```
command="jidr daemon dial",restrict ssh-ed25519 AAAA… me@laptop
```

`restrict` turns off port, agent and X11 forwarding, a pty and `~/.ssh/rc`; `command=` makes every login run the bridge whatever the client asks for. `jidr` must be found by the server user's `ssh` environment; if it isn't on that `PATH`, put its absolute path in the line. The server confines a remote connection to its transfers folder, and this key is what makes that confinement hold: a full login could run `jidr` on the server without it.

### Tailscale, not open ports

Don't put `ssh` on the public internet for this. Put the server and your clients on a [Tailscale](https://tailscale.com) network (or another VPN) and save the host by its tailnet name: `jidr remote add mini ssh://me@mini`. Nothing then listens for strangers, and you don't forward any port.

### Confinement is not a boundary on a Mac server with Xcode

On a Mac server that has Xcode, confinement isn't a boundary. A simulator app runs as a host process under the service account, so whoever can install one (`simulator.install`) and launch it (`simulator.launch`) can read the server's files. Jidr doesn't refuse those commands on a confined connection. Give a key to a client only if you would let it run code as the server's user.

## Checking a server: `jidr server status`

Run it on the server, or from your own machine with `--host`:

```bash
jidr server status               # this machine
jidr --host mini server status   # the saved host "mini"
jidr --json server status
```

It reports what a server needs, from the daemon that answers:

- **Daemon**: its version, pid, uptime and operating system.
- **Server mode**: whether the daemon was started with `jidr daemon --server`. Without it the daemon exits when idle, so a remote client finds it gone.
- **Hypervisor**: KVM on Linux (HVF on a Mac), and why it isn't usable when it isn't (for example, the user isn't in the `kvm` group).
- **Xcode** (Mac only): whether Xcode's simulator tools answer.
- **Android SDK and images**: the SDK the daemon uses, its emulator version and the installed system images.
- **RAM budget**: what running devices use of the budget.
- **Remote connections**: the open connections that arrived over `ssh` (`jidr daemon dial`).
- **Transfers folder**: how much of the `transfers_max_mb` cap the files uploaded by remote clients use.
- **GUI session** (Mac only): whether the daemon's user has a GUI session. Emulators and simulators on a Mac need one, so a Mac server needs a logged-in user (or automatic login). The check runs `launchctl print gui/<uid>` (the program in `JIDR_LAUNCHCTL`, if set).

Anything that would stop remote use is listed as a `Warning:` line (and in `warnings` with `--json`). The command works whether or not a daemon was running: it starts one as every command does, but a daemon it starts is not in server mode, so on a server check the one the service manager keeps running.

## Adding a server on your laptop

On the server, run `jidr server install` and check it (`jidr server status`). Then give your laptop's key the `authorized_keys` line from above, and on the laptop:

```bash
jidr remote add mini ssh://me@mini          # checks ssh, jidr and the protocol, then saves it
jidr remote ls                              # the saved hosts
jidr remote test mini                       # version, devices and RAM budget
jidr remote rm mini                         # forget it (nothing changes on the server)
```

`remote add` saves the host in `hosts.json` in Jidr's data folder, and removes it again if the check fails. The error names the cause: an untrusted host key (connect once with plain `ssh` to accept it), a refused key, a server without `jidr` on its `PATH`, or an unreachable host. The URL form is `ssh://[user@]host[:port]`; host names and the exact rules are in [cli.md](cli.md#remote-hosts).

## Using a server from the CLI

Put `--host` before any command, or write a device as `host/device`:

```bash
jidr --host mini server status                   # is the server ready
jidr --host mini image list --installed          # the images on the server
jidr --host mini device create Pixel --image 35  # create a device there
jidr --host mini device start Pixel              # boot it and wait
jidr --host mini install Pixel app.apk           # app.apk is uploaded, installed, then the copy is deleted
jidr input tap mini/Pixel 540 1200               # host/device picks the host
jidr --host mini pull Pixel /sdcard/Download/report.txt ./report.txt
jidr device list --all-hosts                     # this machine and every saved host
JIDR_HOST=mini jidr device list                  # every command of this shell goes to mini
```

On a Mac server, iOS simulators work the same way:

```bash
jidr --host mini sim list
jidr --host mini sim screenshot <udid> -o shot.png
```

Files you name move for you: an input file is uploaded and removed after the command, and an output file is downloaded to the path you gave. Which commands do this, and the limits (a file is sent again each time; a folder is refused except for `sim install`), are in [cli.md](cli.md#remote-hosts).

## Using a server from an AI agent

`jidr mcp --host mini` serves the MCP tools for the server's devices, and screenshots come back inline. Add it to Claude Code with `claude mcp add jidr-mini -- jidr mcp --host mini`. Leases survive a dropped connection. The setup, file handling and lease rules are in [mcp.md](mcp.md#remote-hosts).

## What doesn't work yet

Phase 1 is the CLI and MCP only:

- **No desktop app.** Jidr.app doesn't show remote hosts or their devices yet (phase 2, [#140](https://github.com/jidr-dev/jidr/issues/140)). There is no remote video stream, so there is no remote player.
- **No interactive shells.** `jidr phone shell` without a command and `jidr sync …` are not available on a host (exit 2); give `phone shell` a command to run.
- **No synced folders.** `jidr sync` doesn't run on a remote host.
- **No adb forwarding.** There is no `jidr remote adb`, so a tool on your laptop can't reach the server's adb or emulator ports through Jidr yet.
- **One host per MCP server.** `jidr mcp --host` serves one host; there is no multi-host MCP and no placement across hosts.
- **Folders.** Pulling a folder from a device is not supported on a host, and `push` of a folder is refused.
- **Windows clients are untested** and have no connection sharing; Windows can't be a server.
- **`ssh` only.** There is no native TLS listener or pairing; use a VPN such as Tailscale (above).
- **Events published while a connection was down are lost**, and a recording does not survive a lost connection. A call in flight when the link drops fails with "connection to <host> was lost".
- **Local-only commands.** `doctor`, `uninstall`, `server install|uninstall` and `daemon run|stop` act on the machine you run them on and refuse `--host`.

The server's confinement also isn't a boundary on a Mac with Xcode (see above).

## What gate 0a measured

Gate 0a is a hands-on check of this design on real machines: a Linux AWS machine with KVM and a Mac reached over `ssh localhost`. **It has not been recorded yet, so this guide states no timing, speed or compatibility from it.** The sections below get their results when it is.

### Per-call overhead

<!-- GATE0A: per-call overhead of a command over ssh, with and without ControlMaster; record the ssh version, the client and server machines, and how the number was measured -->

### Upload speed

<!-- GATE0A: speed of uploading a 100 MB file through `jidr --host <name> install` or `push`; record the link, the machines and the method -->

### Simulators

<!-- GATE0A: simulator boot from the LaunchAgent compared with a bare SSH session, and whether the XCTest runner taps in each; this repeats the Mac claim above, so record it once and link it -->

### End to end

<!-- GATE0A: install, tap, screenshot and pull end to end on the Linux AWS box with KVM and on the Mac (`ssh localhost`); record the images, API levels and what failed -->
