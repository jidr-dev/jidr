//! The audit log of remote connections (D53): `<logs>/audit.log`, one JSON
//! object per line.

use std::io::Write;
use std::net::SocketAddr;
use std::path::PathBuf;

use jidr_core::rpc::DialParams;
use jidr_tls::Pin;
use serde_json::{Value, json};

/// Appends audit lines. A failed write is logged, never fatal.
#[derive(Debug)]
pub struct AuditLog {
    path: PathBuf,
}

/// How a remote connection reached the daemon.
#[derive(Debug)]
pub(crate) enum Origin {
    /// Bridged by `jidr daemon dial` over `ssh`; the `dial` line's params.
    Ssh(DialParams),
    /// Accepted by the TLS listener (D57): the peer's address, its key's pin
    /// and, for a paired key, the client's name.
    Tls {
        peer: SocketAddr,
        pin: Pin,
        client: Option<String>,
    },
}

/// What the daemon knows about a remote connection: where it came from and,
/// after `hello`, what it calls itself.
#[derive(Debug)]
pub(crate) struct RemoteConn {
    pub(crate) origin: Origin,
    pub(crate) client: std::sync::OnceLock<String>,
}

impl RemoteConn {
    pub(crate) fn new(origin: Origin) -> Self {
        Self {
            origin,
            client: std::sync::OnceLock::new(),
        }
    }

    /// Who the client is, the same on each of its connections (a client
    /// that reconnects gets a new connection id): `tls:<pin>` for a TLS key,
    /// `ssh:<address>` for the client address `dial` reports
    /// (`SSH_CONNECTION`, else `SSH_CLIENT`), or `ssh` when it reports none
    /// (a `dial` run on the server itself). Every `ssh` key logs in as the
    /// server's one user and `dial` can't tell keys apart, so over ssh this
    /// is the client's address: clients behind one address are one client.
    pub(crate) fn identity(&self) -> String {
        match &self.origin {
            Origin::Tls { pin, .. } => format!("tls:{pin}"),
            Origin::Ssh(dial) => {
                let address = [&dial.ssh_connection, &dial.ssh_client]
                    .into_iter()
                    .flatten()
                    .find_map(|v| v.split_whitespace().next());
                match address {
                    Some(a) => format!("ssh:{a}"),
                    None => "ssh".to_owned(),
                }
            }
        }
    }

    fn entry(&self, event: &str, conn: u64) -> Value {
        let mut entry = json!({
            "time": chrono::Utc::now().to_rfc3339(),
            "event": event,
            "connection": conn,
            "client": self.client.get(),
        });
        let Some(obj) = entry.as_object_mut() else {
            return entry;
        };
        match &self.origin {
            Origin::Ssh(dial) => {
                obj.insert("transport".into(), json!("ssh"));
                obj.insert("ssh_client".into(), json!(dial.ssh_client));
                obj.insert("ssh_connection".into(), json!(dial.ssh_connection));
            }
            Origin::Tls { peer, pin, client } => {
                obj.insert("transport".into(), json!("tls"));
                obj.insert("peer".into(), json!(peer.to_string()));
                obj.insert("pin".into(), json!(pin.to_string()));
                obj.insert("client_name".into(), json!(client));
            }
        }
        entry
    }
}

impl AuditLog {
    pub fn new(path: PathBuf) -> Self {
        Self { path }
    }

    /// A remote connection said `hello`.
    pub(crate) fn connection(&self, conn: u64, remote: &RemoteConn) {
        self.append(&remote.entry("connection", conn));
    }

    /// A remote connection runs a destructive command.
    pub(crate) fn command(&self, conn: u64, remote: &RemoteConn, method: &str) {
        let mut entry = remote.entry("command", conn);
        if let Some(obj) = entry.as_object_mut() {
            obj.insert("method".into(), json!(method));
        }
        self.append(&entry);
    }

    /// A remote connection opened a stream (a shell pipe runs any command
    /// on the device; a screen stream shows it).
    pub(crate) fn stream(
        &self,
        conn: u64,
        remote: &RemoteConn,
        kind: &str,
        target: &str,
        device: &str,
    ) {
        let mut entry = remote.entry("stream", conn);
        if let Some(obj) = entry.as_object_mut() {
            obj.insert("kind".into(), json!(kind));
            obj.insert("target".into(), json!(target));
            obj.insert("device".into(), json!(device));
        }
        self.append(&entry);
    }

    /// An unpaired TLS key paired as `name` (D57); `remote` is the
    /// connection's new, paired origin.
    pub(crate) fn paired(&self, conn: u64, remote: &RemoteConn, name: &str) {
        let mut entry = remote.entry("paired", conn);
        if let Some(obj) = entry.as_object_mut() {
            obj.insert("name".into(), json!(name));
        }
        self.append(&entry);
    }

    /// A `pair` with a wrong, used or expired secret (D57). The secret is
    /// never written.
    pub(crate) fn pair_failed(&self, conn: u64, remote: &RemoteConn) {
        self.append(&remote.entry("pair_failed", conn));
    }

    /// `server.revoke` removed the paired TLS client `name` (D57) and closed
    /// `closed` of its connections. Run on the server itself, so the line has
    /// no connection.
    pub(crate) fn revoked(&self, name: &str, pin: &str, closed: usize) {
        self.append(&json!({
            "time": chrono::Utc::now().to_rfc3339(),
            "event": "revoked",
            "name": name,
            "pin": pin,
            "closed": closed,
        }));
    }

    fn append(&self, entry: &Value) {
        let result = (|| {
            if let Some(dir) = self.path.parent() {
                std::fs::create_dir_all(dir)?;
            }
            let mut line = entry.to_string();
            line.push('\n');
            let mut opts = std::fs::OpenOptions::new();
            opts.create(true).append(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                opts.mode(0o600);
            }
            opts.open(&self.path)?.write_all(line.as_bytes())
        })();
        if let Err(e) = result {
            tracing::warn!("{}: {e}", self.path.display());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ssh(client: Option<&str>, connection: Option<&str>) -> RemoteConn {
        RemoteConn::new(Origin::Ssh(DialParams {
            ssh_client: client.map(str::to_owned),
            ssh_connection: connection.map(str::to_owned),
        }))
    }

    /// ST-22: a reconnected client has the same identity; another key or
    /// address hasn't.
    #[test]
    fn identity_is_the_tls_key_or_the_ssh_address() {
        let a = ssh(Some("10.0.0.2 5000 22"), Some("10.0.0.2 5000 10.0.0.1 22"));
        let again = ssh(Some("10.0.0.2 6000 22"), Some("10.0.0.2 6000 10.0.0.1 22"));
        assert_eq!(a.identity(), "ssh:10.0.0.2");
        assert_eq!(a.identity(), again.identity());
        assert_eq!(
            ssh(Some("10.0.0.2 5000 22"), None).identity(),
            "ssh:10.0.0.2"
        );
        assert_eq!(ssh(Some("fe80::1 5000 22"), None).identity(), "ssh:fe80::1");
        assert_ne!(a.identity(), ssh(Some("10.0.0.3 5000 22"), None).identity());
        assert_eq!(ssh(None, None).identity(), "ssh");
        assert_eq!(ssh(Some(" "), None).identity(), "ssh");

        let tls = |key: &[u8], port: u16| {
            RemoteConn::new(Origin::Tls {
                peer: SocketAddr::from(([127, 0, 0, 1], port)),
                pin: Pin::of(key),
                client: Some("laptop".into()),
            })
        };
        let laptop = tls(b"laptop", 4000);
        assert_eq!(laptop.identity(), format!("tls:{}", Pin::of(b"laptop")));
        // Another connection of the same key, from another port.
        assert_eq!(laptop.identity(), tls(b"laptop", 4001).identity());
        // Another key, even under the same name.
        assert_ne!(laptop.identity(), tls(b"box", 4000).identity());
        assert_ne!(laptop.identity(), a.identity());
    }
}
