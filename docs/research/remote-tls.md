# Research: a native TLS listener for remote hosts

- **Status:** decided as D57 (2026-12-07). Phase 4 of remote hosts (D53, `docs/research/remote-devices-plan.md` § 5). The maintainer settled nine questions (Q1–Q9 in [`remote-tls-plan.md`](remote-tls-plan.md)). Nothing is built yet. The build waits for remote hosts part 3 to merge and for the maintainer's go ("demand for a path without SSH").
- **Date:** 2026-12-07
- **Question:** how can a laptop reach the `jidr daemon` on a Linux server or a Mac without SSH, with the same rights and safety as phase 1's `ssh … jidr daemon dial`?
- **Issue:** a new `upcoming feature` issue, linked to #136 (draft in § 9).

## Summary

- **Phase 1 already gives the shape.** A `dial` connection is a remote connection. Its paths are confined to the transfers folder, `daemon.shutdown` and the remote-path settings are refused, and it is written to the audit log. A TLS connection becomes one more way to open such a connection. Nothing above the transport changes.
- **The listener lives in the daemon.** `handle_connection` in `crates/jidr-daemon/src/server.rs` already takes any boxed byte stream, so a TLS stream fits next to the Unix socket. The daemon then owns the paired clients and can close a removed client's connections at once.
- **Pairing uses a token you paste, not a short code.** `jidr server pair` prints a one-time token that holds the server key's SHA-256 and a 128-bit secret, in the style of Docker swarm's join tokens and kubeadm's `--discovery-token-ca-cert-hash`. The client pins the server from the token (no trust on first use) and proves itself by sending the secret inside the verified TLS connection. That needs no password-authenticated key exchange.
- **TLS:** `rustls` 0.23 with the `aws-lc-rs` provider, TLS 1.3 only, and raw public keys (RFC 7250) instead of X.509 certificates. Both crates already ship in Jidr through `reqwest` in `jidr-sdk`, so no new licence enters the release (D18).
- **Recommendation:** build it as one part of nine phases once remote hosts part 3 has merged and someone asks for a path without SSH. SSH stays the recommended transport.

## 1. What phase 1 left for this

Phase 1 (D53, PRs #143, #151, #153, part 3 in progress) gives:

| Piece | Where | What phase 4 reuses |
|---|---|---|
| Remote connections | `server.rs`: a `dial` line marks a connection remote (`RemoteConn`), before `hello` and at most once | The same flag, set by the transport instead of a line |
| Protocol match | `hello` on a remote connection compares `protocol`, not the release | Unchanged |
| Confinement | `Daemon::confine`, `CallCtx.remote`, `remote_paths` (default `confined`) | Unchanged: a TLS client is confined like a `dial` client |
| Refusals | `daemon.shutdown` and `settings.set` of `remote_paths` / `transfers_max_mb` on remote connections | Unchanged, plus the new `server.*` commands |
| Audit log | `<logs>/audit.log` (`audit.rs`) | Gains a `transport` field and the TLS client's name, key and address |
| Hosts | `hosts.json` (`{name, url, added_at}`), `host/device` names, `--host`, `JIDR_HOST` | `url` may be `jidr://host:port`; an entry gains an optional `pin` |
| Reconnects | `jidr-client`: `Remote::redial` re-runs `ssh` with backoff | The same loop, with a TLS dialer next to the `ssh` one |
| Server mode | `jidr daemon --server`; `jidr server install` / `status` (part 3) | The listener runs only on a server daemon; `status` shows it |

## 2. Threat model

What a reachable daemon grants: full control of every device on the host, and whatever the daemon's user can do through commands with paths (`docs/research/remote-devices.md` § 7). A listener puts that on a TCP port, so:

| Threat | Answer |
|---|---|
| Someone on the network reaches the port | TLS 1.3 with mutual authentication. The server only accepts keys it has paired; an unknown key may only call `pair`. No unauthenticated mode, not even "for the LAN" (research § 7, rule 2). |
| A machine in the middle while pairing | The token holds the server key's hash, so the client checks the server before it sends the secret. The secret has 128 bits, so it can't be guessed or tried offline. |
| A pairing token leaks (shell history, a chat) | It works once and expires after 10 minutes by default (at most an hour). `jidr server clients` lists every paired client, and `jidr server clients rm` removes one. |
| A paired laptop is lost or its key copied | `jidr server clients rm <name>` removes the key and closes its live connections at once. |
| An agent on the server (local MCP) opens the listener or mints tokens | `server.listen`, `server.pair` and `server.revoke` are destructive: MCP needs `--allow-destructive` (D5). |
| A paired client tries to do more than a `dial` client | It can't: it is a remote connection. Paths are confined, `daemon.shutdown` and the remote-path settings are refused, and every `server.*` command is refused. Pairing, listing and removing clients need a local connection on the server. |
| Exposure by accident | The listener is off until `jidr server listen --addr` names an address. A wildcard address prints a warning. The docs say to use a Tailscale or VPN address, never a port open to the internet. adb, the emulator ports and the simulator runner stay on loopback (D53). |
| Resource use before authentication | At most 8 handshakes or unpaired connections at once; 10 s to finish the handshake and 10 s more to pair; lines of at most 4 KiB until paired. A failed `pair` closes the connection. At most 8 pending tokens. |
| Stolen key files on the server or client | Keys live in Jidr's data directory with mode 0600 (per-user folders on Windows clients), like `daemon.sock` and the audit log. Keys are not encrypted at rest: anyone who can read them can already run `jidr` as that user. |

Out of the model: an attacker who already runs code as the daemon's user (they have the socket), and denial of service by flooding the port (use a VPN address).

## 3. Transport options considered

| Option | Verdict |
|---|---|
| **In the daemon:** a second listener that hands TLS streams to `handle_connection`, already marked remote | **Chosen.** No second service, no shared state files, and revocation closes connections directly. |
| A separate `jidr server listen` process bridging TLS to the Unix socket, like a long-running `dial` | Rejected: two processes share the clients file, revocation must reach the other process, and the `dial` line would have to carry the client's identity. |
| QUIC (`quinn`) | Not now. Its gain is no head-of-line blocking for phase 3's streams; over TLS each stream is its own connection anyway (as over SSH, one channel per stream). Revisit with phase 3's numbers. |
| An unauthenticated TCP port | Never (research § 2, option E). |

## 4. Pairing options considered

| Option | How | Verdict |
|---|---|---|
| **A token you paste** | `jidr server pair` → `jidr remote add mini jidr://100.64.0.5:7444 --pair <token>`. The token holds the server key's SHA-256 and a 128-bit secret. | **Chosen.** Docker swarm's join token holds "the digest of the root CA's certificate and a randomly generated secret" (Docker's swarm PKI docs). kubeadm's `--discovery-token-ca-cert-hash` pins a hash of the CA's public key (SPKI, as in RFC 7469). No new cryptography. |
| A six-digit code with SPAKE2 | Like adb's wireless pairing on Android 11 and later: short to type. The PAKE must be bound to the TLS session (an exporter, RFC 8446 § 7.5). | Rejected for now: the `spake2` crate's repository (RustCrypto/PAKEs) says its crates "have not yet received any formal cryptographic and security reviews", and Jidr would own the binding. A short code without a PAKE can be tried offline by anyone in the middle. |
| Trust on first use plus comparing fingerprints by eye | Syncthing-style device IDs, checked by the user | Rejected: people don't compare 64 hex digits. |

## 5. TLS choices

- **Library:** `rustls` 0.23 (Apache-2.0 OR ISC OR MIT) with `tokio-rustls` 0.26 and the `aws-lc-rs` provider (`aws-lc-rs`: ISC AND (Apache-2.0 OR ISC); `aws-lc-sys` adds MIT and BSD-3-Clause parts). All are in `Cargo.lock` today: `jidr-sdk` uses `reqwest` with its `rustls` feature, which selects `aws-lc-rs`, and the release and the Windows zip already build them (observed with `cargo tree -i aws-lc-rs`, 2026-12-07). `cargo xtask license-check` is unaffected (no Slint, D18).
- **Raw public keys (RFC 7250):** rustls 0.23 supports them on both sides (`AlwaysResolvesServerRawPublicKeys`, `AlwaysResolvesClientRawPublicKeys`, `requires_raw_public_keys` on both verifiers). There are no certificates, so nothing expires and nothing needs `rcgen`. The pin is the SHA-256 of the key's SubjectPublicKeyInfo, which is what the peer sends.
- **Keys:** ECDSA P-256, generated with `aws_lc_rs::signature::EcdsaKeyPair::generate`, stored as PKCS#8 (`to_pkcs8v1`). The public half is exported as X.509 SPKI DER.
- **Protocol:** TLS 1.3 only, ALPN `jidr`, no session tickets, no 0-RTT. The NDJSON JSON-RPC framing inside is unchanged (`docs/control-protocol.md` § Transport).
- **Debugging:** OpenSSL 3.2 and later can speak raw public keys; older `openssl s_client` can't. That's acceptable for a client-only tool.

## 6. How it fits

**Daemon (`jidr-daemon`).**
- `server.listen {addr?, off?}` saves the address in `<data>/tls/listen.json` and binds it; it only works on a `--server` daemon.
- `server.pair {name?, ttl_s?}` returns a token. Pending tokens live in memory only.
- `server.clients` lists the paired clients (`<data>/tls/clients.json`). `server.revoke {name}` removes one and closes its connections.
- The connection-scoped `pair {secret, name?}` is allowed before `hello` on a TLS connection from an unpaired key.
- Every `server.*` command is refused on remote connections. On Windows, `server.listen` and `server.pair` answer `usage`: servers are Linux and macOS (D53).

**A new crate `jidr-tls` (Apache-2.0)** holds the key files, pins, tokens and both rustls configurations. The daemon and `jidr-client` share it, so `jidr-core` stays free of TLS.

**Client (`jidr-client`).**
- A `jidr://host:port` entry in `hosts.json` connects over TLS with the client's key (`<data>/tls/client.key`, one per install) and checks the server against the entry's `pin`.
- Reconnects reuse phase 1's backoff. A pin mismatch or a removed client is permanent, like a refused SSH key.

**CLI (`apps/jidr`):**
- `jidr server listen --addr <ip:port>` and `--off`;
- `jidr server pair [--name] [--ttl]`;
- `jidr server clients` and `jidr server clients rm <name>`;
- `jidr remote add <name> jidr://… --pair <token>`;
- `jidr server status` shows the listener and how many clients are paired.

**MCP:** nothing new. `jidr mcp --host mini` works over either transport.

**App:** nothing in this phase. Phase 2's Settings › Hosts can accept a `jidr://` host with a token later.

**Phase 3 (streams):** `stream.open` runs on a fresh connection. Over TLS that is one more TLS connection with the same key, so the framing doesn't change.

**Protocol (additive, changelog rows):**
- a TLS transport paragraph;
- the connection-scoped `pair`;
- `server.listen`, `server.pair`, `server.clients`, `server.revoke`;
- `usage` with `details.reason: "not_paired"` for an unpaired key;
- `daemon.status` gains `listen`.

No error code, event topic or existing result changes meaning.

## 7. Platforms

| | Server (listener) | Client |
|---|---|---|
| macOS | yes (a `--server` daemon from the LaunchAgent) | yes |
| Linux | yes (the systemd user unit) | yes |
| Windows | `usage`: servers are Linux and macOS (D53) | yes, and without OpenSSH set up, which is the main gain for Windows clients |

## 8. Out of scope

Rotating the server key (re-pair instead); expiring client keys; one key per host on the client; the OS keychain; QUIC; the app's UI for `jidr://` hosts (phase 2 or later); per-user rights on one server (D53: everyone who reaches the daemon is equal).

## 9. Issue draft

> Not posted. The maintainer posts it with `gh issue create --label "upcoming feature"`.

**Title:** Remote hosts: a native TLS listener with pairing

**Body:**

Phase 4 of remote hosts (#136, D53; research in `docs/research/remote-tls.md`, plan in `docs/research/remote-tls-plan.md`, D57). Phase 1 reaches a server's daemon through the user's own `ssh`. This adds a path without SSH, for servers where SSH isn't available and for Windows laptops without OpenSSH set up.

- `jidr server listen --addr 100.64.0.5:7444` starts a TLS 1.3 listener in the server's daemon (off by default; a Tailscale or VPN address is recommended).
- `jidr server pair` prints a one-time token. `jidr remote add mini jidr://100.64.0.5:7444 --pair <token>` pins the server's key and pairs the laptop's key.
- `jidr server clients` lists paired clients; `jidr server clients rm <name>` removes one and closes its connections.
- A paired client has exactly the rights of an SSH key limited to `jidr daemon dial`: confined paths, no `daemon.shutdown`, no server settings, no pairing.
- rustls with aws-lc-rs (already shipped), raw public keys, no new licence.

Starts once remote hosts part 3 has merged and there is demand for a path without SSH.

## 10. Sources

All public, per `docs/clean-room.md`.

| Source | What it informed |
|---|---|
| RFC 8446 (TLS 1.3), § 7.5 (exporters) | TLS 1.3 only; why a PAKE would need channel binding |
| RFC 7250 (raw public keys in TLS) | Keys without certificates |
| RFC 7469 (SPKI pins) | Pinning the SHA-256 of the SubjectPublicKeyInfo |
| rustls 0.23.45 API docs and source (`verify.rs`, `server/handy.rs`, `client/handy.rs`) | Raw public key support on both sides |
| aws-lc-rs 1.18.2 API docs (`EcdsaKeyPair::generate`, `to_pkcs8v1`, `PublicKeyX509Der`) | Key generation and storage |
| Docker: swarm PKI (<https://docs.docker.com/engine/swarm/how-swarm-mode-works/pki/>) | A join token holding a CA digest and a secret |
| Kubernetes: `kubeadm join` (<https://kubernetes.io/docs/reference/setup-tools/kubeadm/kubeadm-join/>) | Pinning a public key hash at join time |
| Android: `adb` wireless debugging (<https://developer.android.com/tools/adb>) | The six-digit pairing code it uses, and why Jidr doesn't copy it |
| RustCrypto/PAKEs README (<https://github.com/RustCrypto/PAKEs>) | Its crates have had no formal security review |
| Syncthing device IDs (<https://docs.syncthing.net/dev/device-ids.html>) | Fingerprints compared by eye, rejected |
