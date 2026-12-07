# Remote hosts

Jidr can run its devices on another Mac or Linux machine and drive them from this one over `ssh` (D53). This guide grows with the feature; for now it covers checking a server. The commands for using a host (`jidr remote`, `--host`) are in [cli.md](cli.md#remote-hosts).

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
