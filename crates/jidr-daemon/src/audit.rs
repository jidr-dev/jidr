//! The audit log of remote connections (D53): `<logs>/audit.log`, one JSON
//! object per line.

use std::io::Write;
use std::path::PathBuf;

use jidr_core::rpc::DialParams;
use serde_json::{Value, json};

/// Appends audit lines. A failed write is logged, never fatal.
#[derive(Debug)]
pub struct AuditLog {
    path: PathBuf,
}

/// What the daemon knows about a remote connection: where it came from (the
/// `dial` line) and, after `hello`, what it calls itself.
#[derive(Debug)]
pub(crate) struct RemoteConn {
    pub(crate) source: DialParams,
    pub(crate) client: std::sync::OnceLock<String>,
}

impl RemoteConn {
    pub(crate) fn new(source: DialParams) -> Self {
        Self {
            source,
            client: std::sync::OnceLock::new(),
        }
    }

    fn entry(&self, event: &str, conn: u64) -> Value {
        json!({
            "time": chrono::Utc::now().to_rfc3339(),
            "event": event,
            "connection": conn,
            "client": self.client.get(),
            "ssh_client": self.source.ssh_client,
            "ssh_connection": self.source.ssh_connection,
        })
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
    /// on the device).
    pub(crate) fn stream(&self, conn: u64, remote: &RemoteConn, target: &str, device: &str) {
        let mut entry = remote.entry("stream", conn);
        if let Some(obj) = entry.as_object_mut() {
            obj.insert("target".into(), json!(target));
            obj.insert("device".into(), json!(device));
        }
        self.append(&entry);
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
