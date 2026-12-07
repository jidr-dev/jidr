# Plan: agents across hosts (remote hosts phase 5, D58)

- **Status:** plan for D58. Nothing is built yet.
- **Date:** 2026-12-07
- **Inputs:** the research in [`remote-agents.md`](remote-agents.md), phase 5 of [`remote-devices-plan.md`](remote-devices-plan.md) § 5, D53, and the maintainer's answers recorded in the research note § 6.
- **Scope:** multi-host MCP (`host/device` in every tool, `command_run {host}`) and `host: "any"` placement by `host.budget`, in one pull request of seven commits.
- **Gate:** phase 1 in use: phase 1's part 3 (`jidr mcp --host`, MCP leases across reconnects) is merged, and the maintainer says phase 1 is in use.

## 1. Decisions

See the research note § 6. In short: one `jidr mcp` serves this machine and every saved host (`--host X` narrows it to X); `host: "any"` picks the eligible host with the most free budget where the device fits; `base.list` gains `expected_mb`; results gain `host` and `device_ref`; placement is MCP-only for now, but its ranking lives in `jidr-client`; `any` and `local` are reserved host names.

## 2. Design notes

**Clients per host.** MCP keeps this machine's client (as today) and a map from host name to client, filled on first use with `Client::connect_host`. A failed connection isn't cached: the next call tries again, and its error says which host (`details.host`). Each remote client reconnects by itself (phase 1). MCP watches each one's `subscribe_reconnects` and renews the leases it holds on that host.

**Routing.** A `device` value goes through `Hosts::resolve`. `mini/Pixel` goes to `mini` as `Pixel`; any other name stays on this machine, or on X with `--host X`. A prefix naming a host other than X under `--host X` is `usage`. For `command_run`, `host` and a prefix in `params.device` must agree, with the same messages as the CLI's `remote::route`. `hosts.json` is read again when a name's prefix is unknown, so a host added while MCP runs works without a restart.

**What MCP remembers.** Lease id → host (from `pool_get` and `simulator_lease`, forgotten on release), and job id → host (from a `command_run` that returns a pending job). `pool_release {lease}`, `simulator_release {lease}` and `jobs_cancel {job}` use that map when `host` is left out.

**Placement (`host: "any"`).** For each host MCP serves, in parallel with 10 s each: `host.budget`; for a pool request, `base.list` (the base by name or id, and its `expected_mb`); for a simulator, `hello.host.os == "macos"` and `simulator.lease` in `commands.list`. Then rank: hosts where `free_mb = budget_mb − used_mb ≥ need_mb` first, by most free room, then this machine first on ties; when none fits, the one with the most free room. Call the first. If it answers `resource_exhausted` and another host fits, try that one, once. The result says where it went and why: `placed: {host, free_mb, need_mb, candidates: [{host, free_mb?, need_mb?, skipped?}]}`. No eligible host: `not_found` (no host has the base) or `sdk` (no host can lease a simulator), listing what each host said. A host older than D58 has no `expected_mb`: its need is taken as unknown, and it is ranked after the hosts whose need is known.

**Tests.** `TestDaemon::start_with_memory` gives each fake host its own RAM size. A test MCP serves one local and two remote `TestDaemon`s, each reached through a fake `ssh` bridge chosen by the destination argument (a test helper in `jidr-testkit`).

## 3. Phases

One pull request, `feat/remote-agents`, seven conventional commits:

| Id | Commit | What |
|---|---|---|
| AG1 | `feat(daemon): base.list reports each base's expected cost` | `expected_mb` on every `base.list` entry; changelog row |
| AG2 | `feat(client): placement across hosts and reserved host names` | `jidr_client::placement` (eligibility, probe, rank); `any` and `local` refused as new host names |
| AG3a | `test(mcp): a fake ssh that reaches a different daemon per host` | a fake `ssh` rule matched on the destination; a multi-host test harness |
| AG3b | `feat(mcp): one jidr mcp serves every saved host` | clients per host, `host/device` in every device tool |
| AG4a | `feat(mcp): host in command_run, command_list and jobs` | `host` params, jobs across connected hosts |
| AG4b | `feat(mcp): lease devices on a chosen host` | `host` on lease tools, `device_ref`, leases renewed per host, releases routed by lease |
| AG5 | `feat(mcp): hosts_list and host "any" placement` | the new tool, placement for `pool_get` and `simulator_lease`, agent instructions and skill |

Every commit carries its docs (`docs/mcp.md`, `docs/remote.md`, `docs/cli.md`, the protocol changelog, `skills/jidr-agent-devices`).

## 4. Risks

- **Agents reach every saved host by default.** That is the decision (Q1), but it widens what an agent can touch after an upgrade. D5 still applies per host, the audit log records every remote connection, and the docs say so where `jidr mcp` is set up.
- **Budgets move while placement runs.** The ranking can be stale by the time `pool.get` arrives; the daemon's admission check and one retry cover it. Two agents placing at once can both pick the same host; `pool.get` then waits there, as it would on one machine.
- **A slow or down host.** Each probe has 10 s; a host that doesn't answer is skipped and listed, never fatal while another host can take the device.
- **Version skew.** A server older than D58 lacks `expected_mb`; one older than phase 1 lacks `simulator.renew` and the input commands. `require_command` names the release it needs.

## 5. Follow-up issue draft

> Not posted. Posted with `gh issue create --label "upcoming feature"` on the maintainer's yes.

**Title:** Agents across hosts

**Body:**

Phase 5 of remote hosts (#136, D53, D58; plan in `docs/research/remote-agents-plan.md`). Phase 1 gives one `jidr mcp` per host (`--host`). This lets one MCP server use devices on this machine and on every saved host:

- `host/device` in every device tool (`screenshot`, `tap`, `ui_dump`, …), `command_run {host}`, `command_list {host}`, jobs across hosts.
- `pool_get {host: "any"}` and `simulator_lease {host: "any"}` place the device on the host with the most free RAM budget where it fits; results carry `device_ref` (`mini/android-35-a1b2c3`).
- A `hosts_list` tool with each host's connection state and budget.
- `base.list` gains `expected_mb` (additive).

Needs phase 1 in use (`jidr mcp --host` and MCP leases across reconnects merged).
