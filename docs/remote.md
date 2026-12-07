# Remote hosts

Jidr can run its devices on another Mac or Linux machine and drive them from this one over `ssh` (D53). This guide covers setting up a server and checking it. The commands for using a host (`jidr remote`, `--host`) are in [cli.md](cli.md#remote-hosts).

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
