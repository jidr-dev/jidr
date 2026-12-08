//! The TLS listener of a server daemon (D57): remote connections over TLS 1.3
//! with raw public keys, for hosts without SSH.
//!
//! It runs only on a `--server` daemon, at the address in
//! `<data>/tls/listen.json`. Each accepted connection goes through
//! [`crate::server::handle_connection`] as a remote connection, exactly like a
//! `dial` one. A key that isn't in `<data>/tls/clients.json` is unpaired: it
//! keeps its handshake slot, has a short time to pair and small lines, and its
//! first request is answered with `not_paired` and closes the connection.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::time::Duration;

use chrono::{DateTime, Utc};
use jidr_core::{ErrorCode, JidrError, JidrPaths, JidrResult, ResultExt};
use jidr_tls::{KeyPair, Pin};
use serde::{Deserialize, Serialize};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, watch};
use tokio::task::JoinHandle;
use tokio_rustls::TlsAcceptor;

use crate::Daemon;
use crate::audit::Origin;

/// Longest request line of an unpaired connection.
pub const UNPAIRED_MAX_LINE: usize = 4 * 1024;

/// The listener's limits on connections that haven't proved who they are.
/// [`Default`] is what a daemon uses; tests shorten the times.
#[derive(Debug, Clone)]
pub struct TlsLimits {
    /// Handshakes at once, and unpaired connections at once (each keeps its
    /// handshake's slot).
    pub handshakes: usize,
    /// How long a TLS handshake may take.
    pub handshake_timeout: Duration,
    /// How long an unpaired connection stays open.
    pub pair_timeout: Duration,
    /// How long to wait before trying again to set up a listener that failed
    /// to start (a VPN address may come up after login).
    pub retry: Duration,
}

impl Default for TlsLimits {
    fn default() -> Self {
        Self {
            handshakes: 8,
            handshake_timeout: Duration::from_secs(10),
            pair_timeout: Duration::from_secs(10),
            retry: Duration::from_secs(30),
        }
    }
}

/// The daemon's TLS listener: started by [`Daemon::serve`] on a server
/// daemon whose `listen.json` holds an address, stopped when serving ends.
#[derive(Debug)]
pub(crate) struct TlsListener {
    listen_file: PathBuf,
    key_file: PathBuf,
    pub(crate) limits: TlsLimits,
    pub(crate) paired: PairedClients,
    task: Mutex<Option<JoinHandle<()>>>,
}

impl TlsListener {
    pub(crate) fn new(paths: &JidrPaths, limits: TlsLimits) -> Self {
        Self {
            listen_file: paths.listen_file(),
            key_file: paths.server_key_file(),
            limits,
            paired: PairedClients::load(&paths.paired_clients_file()),
            task: Mutex::new(None),
        }
    }

    /// Starts listening at the address in `listen.json`, if it holds one.
    /// Errors are logged and retried, never returned: the daemon serves its
    /// socket either way.
    pub(crate) fn start(&self, daemon: &Arc<Daemon>) {
        let Some(addr) = read_listen_file(&self.listen_file) else {
            return;
        };
        if cfg!(windows) {
            tracing::warn!(
                "{}: the TLS listener runs on Linux and macOS servers only (D53); not listening on {addr}",
                self.listen_file.display()
            );
            return;
        }
        let task = tokio::spawn(run(
            Arc::downgrade(daemon),
            addr,
            self.key_file.clone(),
            self.limits.clone(),
            daemon.closing.subscribe(),
        ));
        if let Some(old) = self
            .task
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .replace(task)
        {
            old.abort();
        }
    }

    /// Stops accepting and frees the address. Accepted connections end with
    /// the daemon's `closing`.
    pub(crate) async fn stop(&self) {
        let task = self
            .task
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        if let Some(task) = task {
            task.abort();
            let _ = task.await;
        }
    }
}

/// `listen.json`: `{"addr": "ip:port"}`.
#[derive(Debug, Deserialize)]
struct ListenFile {
    addr: Option<SocketAddr>,
}

/// The address in `listen.json`: `None` when the file is missing, says
/// `null`, or can't be read (logged).
fn read_listen_file(path: &Path) -> Option<SocketAddr> {
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return None,
        Err(e) => {
            tracing::warn!("{}: {e}; not listening over TLS", path.display());
            return None;
        }
    };
    match serde_json::from_str::<ListenFile>(&text) {
        Ok(f) => f.addr,
        Err(e) => {
            tracing::warn!("{}: {e}; not listening over TLS", path.display());
            None
        }
    }
}

/// Sets up the listener (retrying every `limits.retry`), then accepts
/// connections until the daemon closes.
async fn run(
    daemon: Weak<Daemon>,
    addr: SocketAddr,
    key_file: PathBuf,
    limits: TlsLimits,
    mut closing: watch::Receiver<bool>,
) {
    let (listener, acceptor) = loop {
        match bind(&key_file, addr).await {
            Ok(bound) => break bound,
            Err(e) => {
                tracing::warn!(
                    "TLS listener on {addr}: {}; trying again in {} s",
                    e.message,
                    limits.retry.as_secs()
                );
                tokio::select! {
                    _ = tokio::time::sleep(limits.retry) => {}
                    _ = closing.wait_for(|c| *c) => return,
                }
            }
        }
    };
    tracing::info!(%addr, "TLS listener on");
    let permits = Arc::new(Semaphore::new(limits.handshakes));
    loop {
        // A slot first: past the limit, new connections wait in the kernel's
        // backlog, not in the daemon.
        let permit = tokio::select! {
            p = permits.clone().acquire_owned() => match p {
                Ok(p) => p,
                Err(_) => return,
            },
            _ = closing.wait_for(|c| *c) => return,
        };
        let (tcp, peer) = tokio::select! {
            accepted = listener.accept() => match accepted {
                Ok(a) => a,
                Err(e) => {
                    tracing::warn!("TLS accept failed: {e}");
                    continue;
                }
            },
            _ = closing.wait_for(|c| *c) => return,
        };
        let Some(daemon) = daemon.upgrade() else {
            return;
        };
        tokio::spawn(accept(daemon, acceptor.clone(), tcp, peer, permit));
    }
}

/// Loads or creates the server key and binds `addr`.
async fn bind(key_file: &Path, addr: SocketAddr) -> JidrResult<(TcpListener, TlsAcceptor)> {
    let path = key_file.to_path_buf();
    let key = tokio::task::spawn_blocking(move || KeyPair::load_or_create(&path))
        .await
        .map_err(|e| JidrError::unexpected(format!("loading the TLS key: {e}")))??;
    let config = jidr_tls::server_config(&key)?;
    let listener = TcpListener::bind(addr)
        .await
        .map_err(|e| JidrError::usage(format!("cannot listen on {addr}: {e}")))?;
    Ok((listener, TlsAcceptor::from(config)))
}

/// One connection: the handshake under its timeout, then the protocol.
async fn accept(
    daemon: Arc<Daemon>,
    acceptor: TlsAcceptor,
    tcp: TcpStream,
    peer: SocketAddr,
    permit: OwnedSemaphorePermit,
) {
    let timeout = daemon.tls.limits.handshake_timeout;
    let tls = match tokio::time::timeout(timeout, acceptor.accept(tcp)).await {
        Ok(Ok(tls)) => tls,
        Ok(Err(e)) => {
            tracing::debug!(%peer, "TLS handshake failed: {e}");
            return;
        }
        Err(_) => {
            tracing::debug!(%peer, "TLS handshake timed out");
            return;
        }
    };
    let Some(pin) = jidr_tls::peer_pin(tls.get_ref().1) else {
        return;
    };
    let client = daemon.tls.paired.lookup(&pin);
    // An unpaired connection keeps its slot until it closes, so there are at
    // most `limits.handshakes` of them.
    let _slot = client.is_none().then_some(permit);
    let origin = Origin::Tls {
        peer,
        pin: pin.to_string(),
        client,
    };
    let (r, w) = tokio::io::split(tls);
    crate::server::handle_connection(daemon, Box::new(r), Box::new(w), Some(origin)).await;
}

/// One entry of `clients.json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct PairedClient {
    pub(crate) name: String,
    /// `sha256:<64 hex>` of the client's key.
    pub(crate) pin: String,
    pub(crate) paired_at: DateTime<Utc>,
    #[serde(default)]
    pub(crate) last_seen: Option<DateTime<Utc>>,
}

/// `clients.json`: `{"clients": [...]}`.
#[derive(Debug, Default, Serialize, Deserialize)]
pub(crate) struct ClientsFile {
    pub(crate) clients: Vec<PairedClient>,
}

impl ClientsFile {
    /// Reads `path`; a missing file is an empty list.
    pub(crate) fn read(path: &Path) -> JidrResult<Self> {
        match std::fs::read_to_string(path) {
            Ok(text) => serde_json::from_str(&text)
                .ctx(ErrorCode::Unexpected, format!("reading {}", path.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(JidrError::unexpected(format!(
                "reading {}: {e}",
                path.display()
            ))),
        }
    }
}

/// The paired clients, loaded from `clients.json` when the daemon starts.
#[derive(Debug)]
pub(crate) struct PairedClients {
    clients: Mutex<Vec<(Pin, String)>>,
}

impl PairedClients {
    /// Loads `path`. A file that can't be read is logged and trusts no key.
    fn load(path: &Path) -> Self {
        let file = ClientsFile::read(path).unwrap_or_else(|e| {
            tracing::warn!("{}; no TLS client is paired", e.message);
            ClientsFile::default()
        });
        let clients = file
            .clients
            .into_iter()
            .filter_map(|c| match Pin::parse(&c.pin) {
                Ok(pin) => Some((pin, c.name)),
                Err(e) => {
                    tracing::warn!("{}: {}", path.display(), e.message);
                    None
                }
            })
            .collect();
        Self {
            clients: Mutex::new(clients),
        }
    }

    /// The name of the client paired with the key `pin`.
    pub(crate) fn lookup(&self, pin: &Pin) -> Option<String> {
        self.clients
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .find(|(p, _)| p == pin)
            .map(|(_, name)| name.clone())
    }
}
