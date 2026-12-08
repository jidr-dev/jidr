//! `server.*`: the server side of remote hosts over TLS (D57). Every command
//! here runs on the server itself, never over a remote connection.

use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;

use async_trait::async_trait;
use chrono::Utc;
use jidr_core::provider::{CallCtx, CommandProvider, CommandSpec, parse_params};
use jidr_core::{JidrError, JidrResult, check_host_name};
use jidr_tls::PairToken;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::audit::AuditLog;
use crate::pairing::host_alias;
use crate::tls_listener::TlsListener;

/// How long a pairing token works when `ttl_s` isn't given, and its bounds.
const DEFAULT_TTL_S: u32 = 600;
const MIN_TTL_S: u32 = 60;
const MAX_TTL_S: u32 = 3600;

#[derive(Debug, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListenParams {
    /// Where to listen, `ip:port` (a Tailscale or VPN address is best; port 0
    /// picks a free one). Saved in `listen.json` (with the picked port for
    /// port 0), so it survives restarts.
    #[serde(default)]
    pub addr: Option<String>,
    /// Stop listening; open connections stay until they close.
    #[serde(default)]
    pub off: Option<bool>,
}

#[derive(Debug, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PairParams {
    /// The client's name on this server; without it, the name the client
    /// asks for, else `client-<8 hex of its key>`. A taken name gets `-2`,
    /// `-3`…
    #[serde(default)]
    pub name: Option<String>,
    /// How long the token works, in seconds: 60 to 3600 (default 600).
    #[serde(default)]
    pub ttl_s: Option<u32>,
    /// The address clients dial (`ip`, `host`, `ip:port` or `host:port`;
    /// without a port, the listener's). Required when the listener is on
    /// `0.0.0.0` or `::`.
    #[serde(default)]
    pub address: Option<String>,
}

#[derive(Debug, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ClientsParams {}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RevokeParams {
    /// The paired client's name, as `server.clients` lists it.
    pub name: String,
}

pub struct ServerProvider {
    tls: Arc<TlsListener>,
    /// For the `revoked` line of `server.revoke`.
    audit: Arc<AuditLog>,
    /// Runs as a server (`jidr daemon --server`, D53).
    server: bool,
    /// What `server.pair`'s `command` names this server on the client.
    alias: String,
}

impl ServerProvider {
    /// `host_name` is this machine's name (`hello`'s `host.name`).
    pub fn new(tls: Arc<TlsListener>, audit: Arc<AuditLog>, server: bool, host_name: &str) -> Self {
        Self {
            tls,
            audit,
            server,
            alias: host_alias(host_name),
        }
    }

    /// The rules every `server.*` command shares: on the server itself, on
    /// Linux or macOS, in server mode.
    fn check(&self, ctx: &CallCtx, method: &str) -> JidrResult<()> {
        if ctx.remote {
            return Err(JidrError::usage(format!(
                "{method} isn't available on remote connections; run it on the server"
            )));
        }
        if cfg!(windows) {
            return Err(JidrError::usage(format!(
                "{method} isn't available on Windows: servers are Linux and macOS (D53)"
            )));
        }
        if !self.server {
            return Err(JidrError::usage(format!(
                "{method} needs a server daemon; run `jidr server install` first"
            )));
        }
        Ok(())
    }

    /// `server.listen`'s result: `{listening, addr, pin}`. Not listening,
    /// `addr` is the address in `listen.json` the daemon keeps trying, if any.
    fn state(&self) -> Value {
        match self.tls.listening() {
            Some((addr, pin)) => json!({
                "listening": true,
                "addr": addr.to_string(),
                "pin": pin.to_string(),
            }),
            None => json!({
                "listening": false,
                "addr": self.tls.requested().map(|a| a.to_string()),
                "pin": null,
            }),
        }
    }

    async fn listen(&self, p: ListenParams) -> JidrResult<Value> {
        match (p.addr, p.off.unwrap_or(false)) {
            (Some(_), true) => Err(JidrError::usage("pass addr or off, not both")),
            (Some(addr), false) => {
                let addr: SocketAddr = addr.parse().map_err(|_| {
                    JidrError::usage(format!(
                        "addr must be ip:port, like 100.64.0.1:7444, not {addr:?}"
                    ))
                })?;
                self.tls.listen(addr).await?;
                Ok(self.state())
            }
            (None, true) => {
                self.tls.off().await?;
                Ok(self.state())
            }
            (None, false) => Ok(self.state()),
        }
    }

    /// `server.pair`: a one-time token for the listener's key, kept in
    /// memory until it is used or expires.
    fn pair(&self, p: PairParams) -> JidrResult<Value> {
        let Some((bound, pin)) = self.tls.listening() else {
            return Err(JidrError::usage(
                "the TLS listener is off; start it with server.listen {addr} (`jidr server listen --addr <ip:port>`) first",
            ));
        };
        let ttl = p.ttl_s.unwrap_or(DEFAULT_TTL_S);
        if !(MIN_TTL_S..=MAX_TTL_S).contains(&ttl) {
            return Err(JidrError::usage(format!(
                "ttl_s must be {MIN_TTL_S} to {MAX_TTL_S} seconds, not {ttl}"
            )));
        }
        if let Some(name) = &p.name {
            check_host_name(name).map_err(|e| JidrError::usage(format!("name: {}", e.message)))?;
        }
        let url = format!("jidr://{}", dial_address(p.address.as_deref(), bound)?);
        let token = PairToken::generate(pin)?;
        let now = Utc::now();
        let expires_at = now + chrono::Duration::seconds(i64::from(ttl));
        self.tls
            .pairing
            .issue(token.secret, p.name, expires_at, now)?;
        tracing::info!(%expires_at, "pairing token issued");
        Ok(json!({
            "token": token.to_string(),
            "command": format!("jidr remote add {} {url} --pair {token}", self.alias),
            "url": url,
            "expires_at": expires_at,
            "pin": pin.to_string(),
        }))
    }

    /// `server.revoke`: unpairs the client and closes its open connections.
    fn revoke(&self, p: RevokeParams) -> JidrResult<Value> {
        let (pin, closed) = self.tls.paired.revoke(&p.name)?;
        self.audit.revoked(&p.name, &pin, closed);
        tracing::info!(name = %p.name, closed, "TLS client revoked");
        Ok(json!({ "name": p.name, "closed": closed }))
    }
}

/// Where clients dial the listener bound at `bound`: `address` (a port-less
/// one gets the listener's port), else `bound` itself. IPv6 addresses come
/// back in brackets. A wildcard listener needs `address`.
fn dial_address(address: Option<&str>, bound: SocketAddr) -> JidrResult<String> {
    let port = bound.port();
    let Some(address) = address.map(str::trim) else {
        if bound.ip().is_unspecified() {
            return Err(JidrError::usage(format!(
                "the listener is on {bound}, which clients can't dial; pass address, the address clients use, like 100.64.0.5:{port}"
            )));
        }
        return Ok(bound.to_string());
    };
    let bad = || {
        JidrError::usage(format!(
            "address must be ip, host, ip:port or host:port, like 100.64.0.5:{port}, not {address:?}"
        ))
    };
    let ip = address
        .parse::<SocketAddr>()
        .ok()
        .or_else(|| address.parse::<IpAddr>().ok().map(|ip| (ip, port).into()));
    if let Some(addr) = ip {
        if addr.ip().is_unspecified() || addr.port() == 0 {
            return Err(bad());
        }
        return Ok(addr.to_string());
    }
    let (host, port) = match address.rsplit_once(':') {
        Some((h, p)) => (
            h,
            p.parse::<u16>().ok().filter(|p| *p != 0).ok_or_else(bad)?,
        ),
        None => (address, port),
    };
    let host_ok = !host.is_empty()
        && host.len() <= 253
        && host.starts_with(|c: char| c.is_ascii_alphanumeric())
        && host
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-'));
    if !host_ok {
        return Err(bad());
    }
    Ok(format!("{host}:{port}"))
}

#[async_trait]
impl CommandProvider for ServerProvider {
    fn name(&self) -> &str {
        "server"
    }

    fn commands(&self) -> Vec<CommandSpec> {
        vec![
            CommandSpec::new::<ListenParams>(
                "server.listen",
                "Show, move or stop the TLS listener of a server daemon (D57); not on remote connections",
            )
            .destructive(),
            CommandSpec::new::<PairParams>(
                "server.pair",
                "Mint a one-time token that pairs a TLS client with this server (D57); not on remote connections",
            )
            .destructive(),
            CommandSpec::new::<ClientsParams>(
                "server.clients",
                "The TLS clients paired with this server and whether each is connected (D57); not on remote connections",
            ),
            CommandSpec::new::<RevokeParams>(
                "server.revoke",
                "Unpair a TLS client and close its open connections (D57); not on remote connections",
            )
            .destructive(),
        ]
    }

    async fn call(&self, ctx: &CallCtx, method: &str, params: Value) -> JidrResult<Value> {
        match method {
            "server.listen" => {
                self.check(ctx, method)?;
                self.listen(parse_params(params)?).await
            }
            "server.pair" => {
                self.check(ctx, method)?;
                self.pair(parse_params(params)?)
            }
            "server.clients" => {
                self.check(ctx, method)?;
                parse_params::<ClientsParams>(params)?;
                serde_json::to_value(self.tls.paired.list())
                    .map_err(|e| JidrError::unexpected(e.to_string()))
            }
            "server.revoke" => {
                self.check(ctx, method)?;
                self.revoke(parse_params(params)?)
            }
            other => Err(JidrError::usage(format!(
                "server provider has no command {other}"
            ))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dial_addresses() {
        let v4: SocketAddr = "100.64.0.5:7444".parse().unwrap();
        let any: SocketAddr = "0.0.0.0:7444".parse().unwrap();
        let any6: SocketAddr = "[::]:7444".parse().unwrap();
        assert_eq!(dial_address(None, v4).unwrap(), "100.64.0.5:7444");
        assert_eq!(
            dial_address(None, "[fd7a::5]:7444".parse().unwrap()).unwrap(),
            "[fd7a::5]:7444"
        );
        for wildcard in [any, any6] {
            let e = dial_address(None, wildcard).unwrap_err();
            assert_eq!(e.code, jidr_core::ErrorCode::Usage);
            assert!(e.message.contains("address"), "{}", e.message);
        }
        for (given, want) in [
            ("100.64.0.9", "100.64.0.9:7444"),
            ("100.64.0.9:9000", "100.64.0.9:9000"),
            ("fd7a::9", "[fd7a::9]:7444"),
            ("[fd7a::9]:9000", "[fd7a::9]:9000"),
            ("mini.tailnet.ts.net", "mini.tailnet.ts.net:7444"),
            ("mini:9000", "mini:9000"),
        ] {
            assert_eq!(dial_address(Some(given), any).unwrap(), want, "{given}");
        }
        for bad in [
            "",
            "0.0.0.0",
            "[::]:7444",
            "mini:0",
            "mini:x",
            "-x",
            "a b",
            "x;rm",
        ] {
            let e = dial_address(Some(bad), any).unwrap_err();
            assert_eq!(e.code, jidr_core::ErrorCode::Usage, "{bad}");
        }
    }
}
