//! One-time pairing (D57): `server.pair` mints a token, and the
//! connection-scoped `pair` redeems its secret on an unpaired TLS connection.
//!
//! Pending tokens live only in memory, at most [`MAX_PENDING`]. A secret is
//! checked and removed under one lock, so two `pair` calls with the same
//! secret can't both win. A wrong, used or expired secret leaves the pending
//! tokens alone (TL-4). Nothing here logs or returns a secret.

use std::sync::{Mutex, PoisonError};

use chrono::{DateTime, Utc};
use jidr_core::{JidrError, JidrResult, check_host_name};
use jidr_tls::{Pin, secret_matches};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::Daemon;
use crate::audit::{Origin, RemoteConn};

/// Pending tokens at once; one more `server.pair` is `busy`.
pub(crate) const MAX_PENDING: usize = 8;

/// A token `server.pair` handed out and nobody has used yet.
pub(crate) struct Pending {
    secret: [u8; 16],
    /// The client's name chosen on the server (`server.pair {name}`).
    pub(crate) name: Option<String>,
    expires_at: DateTime<Utc>,
}

/// The pending tokens of a server daemon.
#[derive(Default)]
pub(crate) struct Pairing {
    pending: Mutex<Vec<Pending>>,
}

impl std::fmt::Debug for Pairing {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let pending = self
            .pending
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .len();
        f.debug_struct("Pairing")
            .field("pending", &pending)
            .finish()
    }
}

impl Pairing {
    /// Remembers a new token's secret until `expires_at`. `busy` when
    /// [`MAX_PENDING`] unexpired tokens are already pending.
    pub(crate) fn issue(
        &self,
        secret: [u8; 16],
        name: Option<String>,
        expires_at: DateTime<Utc>,
        now: DateTime<Utc>,
    ) -> JidrResult<()> {
        let mut pending = self.pending.lock().unwrap_or_else(PoisonError::into_inner);
        pending.retain(|p| p.expires_at > now);
        if pending.len() >= MAX_PENDING {
            return Err(JidrError::busy(format!(
                "{MAX_PENDING} pairing tokens are already waiting to be used; use one or wait until one expires"
            )));
        }
        pending.push(Pending {
            secret,
            name,
            expires_at,
        });
        Ok(())
    }

    /// Runs `use_token` on the unexpired token whose secret is `secret`, and
    /// removes the token only when that succeeds, so a failure (a
    /// `clients.json` that can't be written) doesn't spend it. All under one
    /// lock, so two `pair` calls with one secret can't both win; every
    /// pending secret is compared in constant time. `None` when no token
    /// matches, leaving the tokens as they were.
    pub(crate) fn redeem<T>(
        &self,
        secret: &[u8],
        now: DateTime<Utc>,
        use_token: impl FnOnce(&Pending) -> JidrResult<T>,
    ) -> Option<JidrResult<T>> {
        let mut pending = self.pending.lock().unwrap_or_else(PoisonError::into_inner);
        pending.retain(|p| p.expires_at > now);
        let mut found = None;
        for (i, p) in pending.iter().enumerate() {
            if secret_matches(&p.secret, secret) {
                found = Some(i);
            }
        }
        let i = found?;
        let used = use_token(&pending[i]);
        if used.is_ok() {
            pending.remove(i);
        }
        Some(used)
    }
}

/// `pair` params: the token's secret (its last 32 hex digits) and the name
/// the client asks for. No `Debug`, so the secret can't reach a log.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PairRequest {
    secret: String,
    #[serde(default)]
    name: Option<String>,
}

/// The answer to a wrong, used or expired secret.
fn pair_refused() -> JidrError {
    JidrError::usage(
        "the pairing token is wrong, already used or expired; get a new one with `jidr server pair` on the server",
    )
    .with_data(json!({ "reason": "pair_refused" }))
}

/// `client-<first 8 hex of the pin>`: a client's name when neither side
/// chose one.
pub(crate) fn default_name(pin: &Pin) -> String {
    format!("client-{}", hex::encode(&pin.as_bytes()[..4]))
}

/// `base`, or `base-2`, `base-3`… for the first one that isn't `taken`.
pub(crate) fn free_name(base: &str, taken: impl Fn(&str) -> bool) -> String {
    if !taken(base) {
        return base.to_owned();
    }
    (2u32..)
        .map(|n| format!("{base}-{n}"))
        .find(|n| !taken(n))
        .unwrap_or_else(|| base.to_owned())
}

/// The name `server.pair`'s `command` gives the server on the client: the
/// first label of this machine's host name, made a valid host name, else
/// `server`.
pub(crate) fn host_alias(host_name: &str) -> String {
    let label = host_name.split('.').next().unwrap_or_default();
    let alias: String = label
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '_' | '-') {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .take(63)
        .collect();
    let alias = alias.trim_start_matches(['-', '_']);
    if check_host_name(alias).is_ok() {
        alias.to_owned()
    } else {
        "server".to_owned()
    }
}

/// `pair {secret}` on a TLS connection whose key is already paired (TL-26):
/// a secret that names a pending token spends it, as a successful `pair`
/// would, so a token shown to a client that turned out to be paired can't
/// pair another key later. `true` when a token was spent. The answer is
/// `already_paired` either way, so nothing here tells the client whether
/// its secret was right.
pub(crate) fn spend(daemon: &Daemon, params: Value) -> bool {
    let Ok(p) = serde_json::from_value::<PairRequest>(params) else {
        return false;
    };
    let mut secret = [0u8; 16];
    hex::decode_to_slice(p.secret.trim(), &mut secret).is_ok()
        && daemon
            .tls
            .pairing
            .redeem(&secret, Utc::now(), |_| Ok(()))
            .is_some()
}

/// `pair {secret, name?}` on the unpaired TLS connection `remote`: redeems
/// the token, adds the client to `clients.json` and returns its name with
/// the connection's new, paired origin. Every error closes the connection;
/// a refused secret is audited as `pair_failed`. When the client can't be
/// saved the token stays valid, and the peer gets a plain `unexpected`
/// (the details, with the server's paths, go to the daemon log).
pub(crate) fn pair(
    daemon: &Daemon,
    conn: u64,
    remote: &RemoteConn,
    params: Value,
) -> JidrResult<(String, RemoteConn)> {
    let Origin::Tls { peer, pin, .. } = &remote.origin else {
        return Err(JidrError::usage(
            "pair is only for a TLS connection whose key isn't paired",
        ));
    };
    let p: PairRequest = serde_json::from_value(match params {
        Value::Null => json!({}),
        p => p,
    })
    .map_err(|e| JidrError::usage(format!("invalid params: {e}")))?;
    if let Some(name) = &p.name {
        check_host_name(name).map_err(|e| JidrError::usage(format!("name: {}", e.message)))?;
    }
    let now = Utc::now();
    let mut secret = [0u8; 16];
    let added = hex::decode_to_slice(p.secret.trim(), &mut secret)
        .ok()
        .and_then(|()| {
            daemon.tls.pairing.redeem(&secret, now, |token| {
                let wanted = token
                    .name
                    .clone()
                    .or_else(|| p.name.clone())
                    .unwrap_or_else(|| default_name(pin));
                daemon.tls.paired.add(pin, &wanted, now)
            })
        });
    let name = match added {
        Some(Ok(name)) => name,
        Some(Err(e)) => {
            tracing::warn!(%peer, "pairing a TLS client failed: {}", e.message);
            return Err(JidrError::unexpected(
                "the server couldn't save the pairing (its daemon log says why); the token wasn't used",
            ));
        }
        None => {
            daemon.audit.pair_failed(conn, remote);
            return Err(pair_refused());
        }
    };
    let paired = RemoteConn::new(Origin::Tls {
        peer: *peer,
        pin: *pin,
        client: Some(name.clone()),
    });
    daemon.audit.paired(conn, &paired, &name);
    tracing::info!(%peer, %name, "TLS client paired");
    Ok((name, paired))
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Duration;

    fn now() -> DateTime<Utc> {
        DateTime::from_timestamp(1_800_000_000, 0).unwrap_or_default()
    }

    /// Redeems `secret` with nothing to save: the token's name, if it
    /// matched.
    fn take(p: &Pairing, secret: &[u8], now: DateTime<Utc>) -> Option<Option<String>> {
        p.redeem(secret, now, |t| Ok(t.name.clone()))
            .map(|r| r.unwrap())
    }

    /// CR-7: a token whose client couldn't be saved isn't spent.
    #[test]
    fn a_failed_use_keeps_the_token() {
        let p = Pairing::default();
        let t0 = now();
        p.issue([1; 16], None, t0 + Duration::minutes(10), t0)
            .unwrap();
        let failed = p.redeem(&[1; 16], t0, |_| -> JidrResult<()> {
            Err(JidrError::unexpected("clients.json: permission denied"))
        });
        assert!(matches!(failed, Some(Err(_))));
        assert!(take(&p, &[1; 16], t0).is_some(), "the token was spent");
        assert!(take(&p, &[1; 16], t0).is_none());
    }

    #[test]
    fn a_secret_works_once() {
        let p = Pairing::default();
        let t0 = now();
        p.issue([1; 16], Some("ci".into()), t0 + Duration::minutes(10), t0)
            .unwrap();
        p.issue([2; 16], None, t0 + Duration::minutes(10), t0)
            .unwrap();
        assert!(take(&p, &[3; 16], t0).is_none());
        assert!(take(&p, &[1; 15], t0).is_none());
        let got = take(&p, &[1; 16], t0).unwrap();
        assert_eq!(got.as_deref(), Some("ci"));
        assert!(take(&p, &[1; 16], t0).is_none());
        // A miss left the other token alone.
        assert!(take(&p, &[2; 16], t0).is_some());
    }

    #[test]
    fn a_token_past_expires_at_is_refused() {
        let p = Pairing::default();
        let t0 = now();
        let expires = t0 + Duration::seconds(60);
        p.issue([1; 16], None, expires, t0).unwrap();
        p.issue([2; 16], None, expires, t0).unwrap();
        assert!(take(&p, &[1; 16], expires - Duration::seconds(1)).is_some());
        assert!(take(&p, &[2; 16], expires).is_none());
        assert!(take(&p, &[2; 16], t0).is_none(), "an expired token is gone");
    }

    #[test]
    fn a_ninth_pending_token_is_busy_until_one_expires() {
        let p = Pairing::default();
        let t0 = now();
        for i in 0..MAX_PENDING {
            let ttl = Duration::seconds(60 * (i as i64 + 1));
            p.issue([i as u8; 16], None, t0 + ttl, t0).unwrap();
        }
        let e = p
            .issue([9; 16], None, t0 + Duration::seconds(60), t0)
            .unwrap_err();
        assert_eq!(e.code, jidr_core::ErrorCode::Busy);
        // The first expires: room for one more.
        let later = t0 + Duration::seconds(60);
        p.issue([9; 16], None, later + Duration::seconds(60), later)
            .unwrap();
        assert!(format!("{p:?}").contains("pending: 8"));
    }

    #[test]
    fn concurrent_redeems_of_one_secret_have_one_winner() {
        let p = std::sync::Arc::new(Pairing::default());
        let t0 = now();
        p.issue([7; 16], None, t0 + Duration::minutes(10), t0)
            .unwrap();
        let wins = std::thread::scope(|s| {
            let handles: Vec<_> = (0..8)
                .map(|_| s.spawn(|| take(&p, &[7; 16], t0).is_some()))
                .collect();
            handles
                .into_iter()
                .map(|h| h.join().unwrap_or(false))
                .filter(|won| *won)
                .count()
        });
        assert_eq!(wins, 1);
    }

    #[test]
    fn names_are_allocated() {
        let pin = Pin::of(b"key");
        let hex = hex::encode(pin.as_bytes());
        assert_eq!(default_name(&pin), format!("client-{}", &hex[..8]));
        let taken = ["ci", "ci-2"];
        assert_eq!(free_name("ci", |n| taken.contains(&n)), "ci-3");
        assert_eq!(free_name("laptop", |n| taken.contains(&n)), "laptop");
    }

    #[test]
    fn host_aliases_are_host_names() {
        assert_eq!(host_alias("Mini.local"), "mini");
        assert_eq!(host_alias("build box"), "build-box");
        assert_eq!(host_alias("--x"), "x");
        assert_eq!(host_alias(""), "server");
        assert_eq!(host_alias("…"), "server");
        assert_eq!(host_alias(&"a".repeat(80)).len(), 63);
    }
}
