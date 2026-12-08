//! `server.*`: the server side of remote hosts over TLS (D57). Every command
//! here runs on the server itself, never over a remote connection.

use std::net::SocketAddr;
use std::sync::Arc;

use async_trait::async_trait;
use jidr_core::provider::{CallCtx, CommandProvider, CommandSpec, parse_params};
use jidr_core::{JidrError, JidrResult};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::tls_listener::TlsListener;

#[derive(Debug, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListenParams {
    /// Where to listen, `ip:port` (a Tailscale or VPN address is best; port 0
    /// picks a free one). Saved in `listen.json`, so it survives restarts.
    #[serde(default)]
    pub addr: Option<String>,
    /// Stop listening; open connections stay until they close.
    #[serde(default)]
    pub off: Option<bool>,
}

pub struct ServerProvider {
    tls: Arc<TlsListener>,
    /// Runs as a server (`jidr daemon --server`, D53).
    server: bool,
}

impl ServerProvider {
    pub fn new(tls: Arc<TlsListener>, server: bool) -> Self {
        Self { tls, server }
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
        ]
    }

    async fn call(&self, ctx: &CallCtx, method: &str, params: Value) -> JidrResult<Value> {
        match method {
            "server.listen" => {
                self.check(ctx, method)?;
                self.listen(parse_params(params)?).await
            }
            other => Err(JidrError::usage(format!(
                "server provider has no command {other}"
            ))),
        }
    }
}
