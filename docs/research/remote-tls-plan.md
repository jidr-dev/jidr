# Plan: a native TLS listener for remote hosts (D57)

- **Status:** approved plan for D57. Nothing is built yet.
- **Date:** 2026-12-07
- **Inputs:** the research in [`remote-tls.md`](remote-tls.md); phase 4 of [`remote-devices-plan.md`](remote-devices-plan.md) § 5; D53; and the maintainer's answers to nine questions (below).
- **Scope:** one pull request of nine phases (T1–T9), one conventional commit each.
- **Starts after:** remote hosts part 3 (`jidr mcp --host`, `jidr server install` and `status`, the remote CI test, `docs/remote.md`) has merged, and the maintainer says there is demand for a path without SSH (Q9).

## 1. Decisions

| # | Question | Decision |
|---|---|---|
| Q1 | Where the listener runs | In the daemon. A TLS connection goes into the same `handle_connection` as a `dial` connection, already marked remote. New commands `server.listen`, `server.pair`, `server.clients` and `server.revoke`. The listener only runs on a `--server` daemon; on others `server.listen` answers `usage` ("run `jidr server install` first"). |
| Q2 | What a paired client may do | Exactly what a `dial` client may do: remote, confined paths, `daemon.shutdown` and the remote-path settings refused, and every `server.*` command refused. An unknown or removed key may only call the connection-scoped `pair` before `hello`. Anything else answers `usage` with `details.reason: "not_paired"` (no new error code). Removing a client closes its live connections. Before authentication: a 10 s handshake timeout, at most 8 handshakes at once, and a failed `pair` closes the connection. The audit log records the transport, the client's name and key, and the peer address. |
| Q3 | Bind address | Off until `jidr server listen --addr <ip:port>` (default port 7444). The address is saved in `<data>/tls/listen.json` and survives restarts; `--off` stops the listener. A wildcard address (`0.0.0.0`, `::`) is allowed but warned about. The docs recommend a Tailscale or VPN address. |
| Q4 | Pairing | A token you paste, not a short code with a PAKE. `jidr server pair` prints `jidr remote add <name> jidr://<addr> --pair <token>`. The token holds the server key's SHA-256 and a 128-bit secret. It works once and expires after 10 minutes by default (at most 60). |
| Q5 | TLS library and keys | `rustls` 0.23 + `tokio-rustls` 0.26 + `aws-lc-rs` (already in the release through `reqwest`). TLS 1.3 only, raw public keys (RFC 7250), ECDSA P-256 keys, pins are the SHA-256 of the SubjectPublicKeyInfo. No `rcgen`, no X.509. |
| Q6 | Where pairing state lives | Server: `<data>/tls/server.key` (0600), `<data>/tls/clients.json` (`{name, pin, paired_at, last_seen}`), `<data>/tls/listen.json`. Pending tokens live only in the daemon's memory. Client: one key per install, `<data>/tls/client.key` (0600). A `hosts.json` entry gets `url: "jidr://host:port"` and an optional `pin`. |
| Q7 | Platforms | TLS clients work on macOS, Linux and Windows. On Windows, `server.listen` and `server.pair` answer `usage`: servers are Linux and macOS (D53). |
| Q8 | Issue | A new `upcoming feature` issue linked to #136 (draft in `remote-tls.md` § 9), posted by the maintainer. Commits cite it and D57. |
| Q9 | When it starts | After remote hosts part 3 has merged and the maintainer gives the go. |

## 2. Design notes the phases rely on

**A new crate, `jidr-tls` (Apache-2.0).** It holds key files (generate, load, save with mode 0600), pins (`sha256:<64 hex>` of the SPKI DER), pairing tokens (`jidr-pair-1.<64 hex pin>.<32 hex secret>`) and the two rustls configurations:
- **server:** presents its raw public key and accepts any client raw public key, so the daemon decides after the handshake;
- **client:** presents its raw public key and accepts only the pinned server key.

Both set ALPN `jidr`, TLS 1.3 only, and no tickets or 0-RTT. `jidr-daemon` and `jidr-client` depend on it. `jidr-core` gets only the paths (`JidrPaths::tls_dir` and the four files).

**Origins.** `RemoteConn` gets an origin, `Ssh {ssh_client, ssh_connection}` (from the `dial` line) or `Tls {peer, pin, client}` (from the listener). `handle_connection` takes the origin a transport already knows, so a TLS connection starts out remote and a `dial` line on it closes it, as a second `dial` does today. Audit lines gain `transport: "ssh" | "tls"`, and TLS lines also gain `peer` and `pin`.

**Commands** (all refused on remote connections with `usage`):

| Command | Params | Result |
|---|---|---|
| `server.listen` | `{addr?: "ip:port", off?: bool}`; neither = show | `{listening, addr, pin}` (`addr` is the bound address, so port 0 shows the real port) |
| `server.pair` | `{name?, ttl_s?, address?}` (default 600, 60–3600; `address` required on a wildcard listener) | `{token, url, command, expires_at, pin}`; `usage` when not listening |
| `server.clients` | `{}` | `[{name, pin, paired_at, last_seen, connected}]` |
| `server.revoke` | `{name}` | `{name, closed}` (connections closed); `not_found` for an unknown name |

**`pair`.** A connection-scoped method allowed before `hello`, only on a TLS connection from a key that isn't paired. Params `{secret, name?}`. The token is matched in constant time against the pending ones and removed on success, under one lock (two `pair` calls with one secret can't both win). The name is the server's `--name`, else the client's (checked with the host-name rules), else `client-<first 8 hex of the pin>`; a taken name gets `-2`, `-3` and so on. The result is `{name}`, and the connection is then paired and may say `hello`. A wrong, used or expired secret answers `usage` with `details.reason: "pair_refused"`, is audited as `pair_failed`, and closes the connection; the pending tokens are left alone.

**Unpaired keys.** Every request other than `pair` on an unpaired TLS connection, `hello` included, answers `usage` with `details.reason: "not_paired"` and closes the connection. Until it is paired, a connection keeps its handshake slot (at most 8), has 10 s to pair, and may send lines of at most 4 KiB. Every request on a paired TLS connection checks that its key is still paired, so a revoke can't race a connection, and closing a revoked connection also stops its requests in flight.

**MCP.** `server.listen`, `server.pair` and `server.revoke` are destructive; MCP refuses `server.*` without `--allow-destructive` (D5), so an agent can't open the listener or mint tokens.

**Client.** `hosts::Target` is `Ssh(SshTarget) | Tls {host, port, pin}`. `jidr://[::1]:7444` takes IPv6 in brackets; a `jidr://` entry needs a `pin`. `Remote` holds a dialer with one method, "open a connection", that either runs `ssh` or does the TLS handshake; `redial`'s backoff doesn't change. Permanent failures:
- `details.tls: "pin_mismatch"`: the server's key changed;
- `not_paired`: removed on the server.

`connect refused` and timeouts are retried. `jidr_client::pair_host(paths, name, url, token, client_name)` checks the token's pin during the handshake, sends `pair` (with the client's own name if given, never the host alias), and saves the host with its pin. Nothing is saved on failure.

**Phase 3 streams.** A `stream.open` connection over TLS is a fresh TLS connection with the same key. Nothing here depends on phase 3, or phase 3 on this.

## 3. Phase overview

| Phase | Commit | Crates | Needs |
|---|---|---|---|
| T1 | `feat(tls): keys, pins and pairing tokens in a new jidr-tls crate` | `jidr-tls` (new), root `Cargo.toml`, `AGENTS.md` | — |
| T2 | `refactor(daemon): connection origins for remote connections` | `jidr-daemon` (`server.rs`, `audit.rs`) | — |
| T3 | `feat(daemon): accept remote connections over TLS` | `jidr-core` (paths), `jidr-daemon` | T1, T2 |
| T4 | `feat(daemon): server.listen` | `jidr-daemon`, `jidr-mcp`, `SECURITY.md` | T3 |
| T5 | `feat(daemon): one-time pairing with server.pair and pair` | `jidr-core`, `jidr-daemon` | T4 |
| T6 | `feat(daemon): list and revoke paired clients` | `jidr-daemon` | T5 |
| T7 | `refactor(client): host targets and a dialer for remote connections` | `jidr-client` | — |
| T8 | `feat(client): jidr:// hosts over TLS` | `jidr-client` | T1, T5, T6, T7 |
| T9 | `feat(cli): jidr server listen, pair and clients, and remote add --pair` | `apps/jidr`, `docs/cli.md`, `docs/remote.md`, `docs/mcp.md`, `skills/jidr` | T8, part 3 |

Each phase carries its own tests, docs and changelog rows. Tests are offline: a `TestDaemon` started as a server, listening on `127.0.0.1`. Two fresh agents reviewed the phases before approval; their fixes are in this file and the build plan. No emulator test: the transport is below every command the emulator tests already cover.

## 4. Risks

- **Raw public keys are less common** than certificates: older OpenSSL can't debug them, and a rustls bug there would hit us. The fallback is self-signed certificates through `rcgen` with the same pins; only `jidr-tls` changes.
- **People will open the port to the internet** despite the docs. The warning on wildcard addresses and the pairing-only mode for unknown keys limit the damage. A brute-force of the token is not possible (128 bits).
- **Keys at rest are not encrypted.** Anyone who can read them can already use the daemon's socket as that user; the docs say so.
- **The `aws-lc-sys` build** (C, NASM on Windows) moves into `jidr-client`, so into the GUI. It already builds on all three CI systems through `jidr-sdk`.
