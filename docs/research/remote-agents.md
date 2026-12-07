# Research: agents across hosts (remote hosts, phase 5)

- **Status:** decided as D58 (2026-12-07). Phase 5 of remote hosts (D53, #136). The maintainer accepted the nine recommendations in § 6. The plan is in [`remote-agents-plan.md`](remote-agents-plan.md).
- **Date:** 2026-12-07
- **Question:** phase 1 lets the CLI reach every saved host (`host/device`), but one `jidr mcp` serves one host (`--host`). How does one MCP server let an agent use devices on this machine and on every server, and choose a host with room for a new device (`host: "any"`)?

## Summary

- **The pieces already exist in `jidr-client`.** Phase 1 added `hosts.json`, the `host/device` rule (`Hosts::resolve`), the SSH transport with reconnects (`Client::connect_host`, `subscribe_reconnects`), files through transfers (`run_with_files`), and a parallel query of every host with a timeout (`jidr device list --all-hosts`). Phase 5 is mostly MCP code over them.
- **Each daemon keeps owning its own devices, budget, jobs and leases (D53).** Nothing becomes global. MCP holds one connection per host, opened on first use, and routes each tool call to the host its device names. Lease ids, job ids and device names stay per host. MCP remembers which host each lease and job came from.
- **Placement is a client decision, as D53's research said.** MCP asks every eligible host for `host.budget`, picks the one with the most free room that fits the request, and calls `pool.get` or `simulator.lease` there. The daemon's admission check stays the authority: a host that filled up in the meantime answers `resource_exhausted`, and MCP tries the next host once.
- **One additive protocol change.** `base.list` entries gain `expected_mb`, so a client can compare a base's cost with a host's free budget without copying the daemon's cost model. Simulators use the documented D51 costs (1 GB slim, 4 GB stock).
- **Recommendation:** one part of seven phases, starting after phase 1's part 3 (`jidr mcp --host`, MCP leases across reconnects) is merged and phase 1 is in use.

## 1. What phase 1 leaves for this phase

Phase 1 (plan § 4, decisions 6, 15 and 17) gives:

| Piece | Where | What phase 5 does with it |
|---|---|---|
| `hosts.json`, `Hosts::resolve` (`mini/Pixel` is remote only when `mini` is a saved host; `mini:Pixel` is refused) | `crates/jidr-client/src/hosts.rs`, `resolve.rs` | MCP resolves every `device` param with it |
| `Client::connect_host`, reconnects with backoff, `subscribe_reconnects` | `crates/jidr-client/src/lib.rs`, `ssh.rs` | one client per host, opened on first use |
| `Client::run_with_files` (uploads `in` paths, downloads `out` paths) | `crates/jidr-client/src/files.rs` | `command_run` and `ca_cert_install` on any host |
| `require_command` (an older server says which release it needs) | `crates/jidr-client/src/lib.rs` | before `input.*`, `ui.dump`, `simulator.renew` and `base.list`'s `expected_mb` |
| `jidr device list --all-hosts` (parallel, 30 s per host, unreachable hosts listed, exit 0) | `apps/jidr/src/remote.rs` | the pattern for `hosts_list` and placement |
| `jidr mcp --host <name>` serves one host (step 7a) | part 3, `crates/jidr-mcp` | kept as is: `--host` narrows MCP to that host |
| MCP records its lease ids and renews them after a reconnect (step 7b) | part 3, `crates/jidr-mcp` | the same, per host |
| `pool.renew` / `simulator.renew` re-bind a lease in grace (decision 15) | `crates/jidr-daemon` (merged, #151) | unchanged |

What the code does today (`origin/main` at `120bdc9`): `JidrMcp` holds one `Arc<Client>`. Every tool calls that client. `DeviceIo` (the screenshot, tap, swipe, text, key and UI-dump paths for emulators, phones and simulators) takes the client it is given, so it works unchanged with a per-host client.

## 2. How it fits

**Daemon.** Unchanged apart from `base.list`'s `expected_mb`, which is the daemon's existing cost model (`budget::expected_mb`: the measured peak of the base's last run, else its RAM plus 2 GB). No new command, error code or event.

**`jidr-client`.** A new `placement` module: a pure ranking of candidates (`{host, eligible, free_mb, need_mb}`) and an async probe of one client (`host.budget`; for a pool request, `base.list`; for a simulator, `hello.host.os` and whether `simulator.lease` is in `commands.list`). It lives in the client crate so the CLI and the desktop app (phase 2) can reuse it later. The host names `any` and `local` become reserved.

**MCP.** A host-keyed set of clients: this machine's client (opened at start, as today) and one per saved host, connected on first use. `hosts.json` is re-read when a name has an unknown prefix, so `jidr remote add` works without restarting MCP. With `--host X` (step 7a) the set holds only X, and a prefix that names another host is `usage`. Tools:

- Device tools (`screenshot`, `tap`, `swipe`, `type_text`, `press_key`, `ui_dump`, `logcat_tail`, `proxy_set`, `proxy_clear`, `ca_cert_install`) route by the `host/` prefix of `device`.
- `command_run` gains `host`; a `host/` prefix in `params.device` routes it too, and the two must agree. `command_list` gains `host`, because an older server may lack commands.
- `jobs_list` lists this machine's jobs and those of every connected host, each tagged with `host`. `jobs_cancel` takes `host`, or uses the host that started the job.
- `pool_get` and `simulator_lease` gain `host`: a host name, or `"any"` for placement. Their results gain `host` (null for this machine) and `device_ref` (`"mini/android-35-a1b2c3"`, `"mini/5CB5…"`), which the agent passes as `device`. `pool_release` and `simulator_release` find the host from the lease or the device's prefix.
- A new read-only `hosts_list` tool: every host MCP serves, with its connection state, OS, version and budget.

D5 is applied per call on the host the call goes to, with that host's `agent_owned` flag. `--allow-destructive` covers every host MCP serves.

**CLI.** Only the reserved names (`jidr remote add any …` is refused). `--host any` for `jidr pool get` and `jidr sim lease` is left for later (§ 6, Q5).

**The desktop app.** Not touched (phase 2 owns hosts in the app).

## 3. Platforms

MCP and the client run on macOS and Linux; Windows clients follow the Windows app (D53 decision 8), and nothing here is Unix-only. Hosts are Linux x86_64 or macOS servers. `simulator.lease` with `host: "any"` considers only macOS hosts that list `simulator.lease`; on none it fails with `sdk` and says that no host can lease a simulator. No `cfg` branch is needed.

## 4. Sources

Jidr's own code, decisions and docs (D5, D42, D50, D51, D53), and the public MCP specification for tool results (`structuredContent`, `isError`). Nothing from Genymotion, no new dependency, nothing for `docs/clean-room.md`.

## 5. Out of scope

- `--host any` in the CLI, and hosts in the desktop app (phase 2).
- Placing `device.create` / `device.start` of a persistent device: placement is for throwaway devices (`pool.get`, `simulator.lease`).
- A shared budget or scheduler across hosts, per-user daemons (D53: one service account per server), moving a running device between hosts.
- Bases copied between hosts: a base must exist on a host for `pool_get` to place there.

## 6. Decisions (maintainer, 2026-12-07)

| # | Question | Decision |
|---|---|---|
| 1 | Which hosts `jidr mcp` serves | This machine and every host in `hosts.json`, each connected on first use. `--host X` keeps step 7a's meaning: X only. The MCP docs say plainly that agents can reach every saved host. |
| 2 | Where `host: "any"` places a device | Among eligible, reachable hosts (10 s each) where it fits, the one with the most free budget; ties go to this machine. When it fits nowhere, the host with the most free room gets it, and `pool.get` waits there as today. |
| 3 | How the client knows the cost | `base.list` entries gain `expected_mb` (additive, the daemon's cost model). Simulators: 1 GB slim, 4 GB stock (D51). The daemon's admission check decides; on `resource_exhausted` MCP tries the next host that fits, once. |
| 4 | How results name a remote device | The daemon's fields stay. MCP adds `host` and `device_ref` (`host/name`); the instructions tell agents to pass `device_ref` as `device`. |
| 5 | Placement in the CLI | MCP only. The ranking lives in `jidr-client` so `--host any` is a small later change. |
| 6 | Reserved host names | `any` and `local` are refused by `jidr remote add`. An existing entry with either name keeps working through its `name/` prefix. |
| 7 | Tracking issue | A new `upcoming feature` issue, "Agents across hosts", linked to #136, drafted in the plan and posted on the maintainer's yes. |
| 8 | Decision row | D58 (claimed with the phase 3 and 4 plans, which use D56 and D57). |
| 9 | Parts and gate | One part, `remote-agents-1`, after phase 1's part 3 is merged and the maintainer says phase 1 is in use. |
