//! The TLS listener of a server daemon (D57): remote connections over TLS 1.3
//! with raw public keys, for hosts without SSH.
//!
//! It runs only on a `--server` daemon, at the address in
//! `<data>/tls/listen.json`. Each accepted connection goes through
//! [`crate::server::handle_connection`] as a remote connection, exactly like a
//! `dial` one. A key that isn't in `<data>/tls/clients.json` is unpaired: it
//! keeps its handshake slot, has a short time to pair and small lines, may
//! only call `pair` ([`crate::pairing`]), and any other first request is
//! answered with `not_paired` and closes the connection.
//!
//! `server.listen` (in [`crate::server_provider`]) moves, starts or stops it
//! while the daemon runs; open connections stay when it stops.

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
use crate::pairing::{Pairing, free_name};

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

/// The bound address and the server key's pin, while the listener accepts.
type Bound = Arc<Mutex<Option<(SocketAddr, Pin)>>>;

/// The daemon's TLS listener: started by [`Daemon::serve`] on a server
/// daemon whose `listen.json` holds an address, moved or stopped by
/// `server.listen`, stopped when serving ends.
#[derive(Debug)]
pub struct TlsListener {
    listen_file: PathBuf,
    key_file: PathBuf,
    pub(crate) limits: TlsLimits,
    pub(crate) paired: PairedClients,
    /// The pending pairing tokens (`server.pair`), in memory only.
    pub(crate) pairing: Pairing,
    task: Mutex<Option<JoinHandle<()>>>,
    bound: Bound,
    /// The serving daemon, set by [`start`](Self::start): accepted
    /// connections are handed to it.
    daemon: Mutex<Weak<Daemon>>,
    /// One `server.listen` change at a time.
    changes: tokio::sync::Mutex<()>,
}

impl TlsListener {
    pub(crate) fn new(paths: &JidrPaths, limits: TlsLimits) -> Self {
        Self {
            listen_file: paths.listen_file(),
            key_file: paths.server_key_file(),
            limits,
            paired: PairedClients::load(&paths.paired_clients_file()),
            pairing: Pairing::default(),
            task: Mutex::new(None),
            bound: Arc::new(Mutex::new(None)),
            daemon: Mutex::new(Weak::new()),
            changes: tokio::sync::Mutex::new(()),
        }
    }

    /// Remembers the serving daemon, then starts listening at the address in
    /// `listen.json`, if it holds one. Errors are logged and retried, never
    /// returned: the daemon serves its socket either way.
    pub(crate) fn start(&self, daemon: &Arc<Daemon>) {
        *self.daemon.lock().unwrap_or_else(PoisonError::into_inner) = Arc::downgrade(daemon);
        self.start_from_file(daemon);
    }

    fn start_from_file(&self, daemon: &Arc<Daemon>) {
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
        self.set_task(tokio::spawn(run(
            Arc::downgrade(daemon),
            addr,
            self.key_file.clone(),
            self.limits.clone(),
            daemon.closing.subscribe(),
            self.bound.clone(),
        )));
    }

    fn set_task(&self, task: JoinHandle<()>) {
        if let Some(old) = self
            .task
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .replace(task)
        {
            old.abort();
        }
    }

    /// Stops accepting and frees the address. Accepted connections stay;
    /// they end with the daemon's `closing`.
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
        *self.bound.lock().unwrap_or_else(PoisonError::into_inner) = None;
    }

    /// The bound address and the server key's pin, while accepting.
    pub(crate) fn listening(&self) -> Option<(SocketAddr, Pin)> {
        *self.bound.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The address in `listen.json`: the one the daemon keeps trying while
    /// it can't bind it.
    pub(crate) fn requested(&self) -> Option<SocketAddr> {
        read_listen_file(&self.listen_file)
    }

    /// `server.listen {addr}`: stops the current listener, binds `addr` now
    /// and saves it in `listen.json`. On an error (`usage` with the OS
    /// message for a bind error) `listen.json` is unchanged and the listener
    /// it names starts again.
    pub(crate) async fn listen(&self, addr: SocketAddr) -> JidrResult<(SocketAddr, Pin)> {
        let _change = self.changes.lock().await;
        let daemon = self
            .daemon
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .upgrade()
            .ok_or_else(|| JidrError::unexpected("the daemon isn't serving"))?;
        self.stop().await;
        let bound = async {
            let (listener, acceptor, pin) = bind(&self.key_file, addr).await?;
            let local = listener
                .local_addr()
                .map_err(|e| JidrError::unexpected(format!("TLS listener on {addr}: {e}")))?;
            write_listen_file(&self.listen_file, Some(addr))?;
            Ok::<_, JidrError>((listener, acceptor, local, pin))
        }
        .await;
        let (listener, acceptor, local, pin) = match bound {
            Ok(b) => b,
            Err(e) => {
                self.start_from_file(&daemon);
                return Err(e);
            }
        };
        tracing::info!(addr = %local, "TLS listener on");
        *self.bound.lock().unwrap_or_else(PoisonError::into_inner) = Some((local, pin));
        self.set_task(tokio::spawn(accept_loop(
            Arc::downgrade(&daemon),
            listener,
            acceptor,
            self.limits.clone(),
            daemon.closing.subscribe(),
        )));
        Ok((local, pin))
    }

    /// `server.listen {off: true}`: stops accepting (open connections stay)
    /// and clears `listen.json`, so the listener stays off after a restart.
    pub(crate) async fn off(&self) -> JidrResult<()> {
        let _change = self.changes.lock().await;
        self.stop().await;
        write_listen_file(&self.listen_file, None)?;
        tracing::info!("TLS listener off");
        Ok(())
    }
}

/// `listen.json`: `{"addr": "ip:port"}`.
#[derive(Debug, Serialize, Deserialize)]
struct ListenFile {
    addr: Option<SocketAddr>,
}

/// Saves `addr` (`null` for none) in `listen.json`, through a temp file.
fn write_listen_file(path: &Path, addr: Option<SocketAddr>) -> JidrResult<()> {
    let text = serde_json::to_string(&ListenFile { addr })
        .ctx(ErrorCode::Unexpected, "writing listen.json")?;
    let tmp = path.with_extension("json.tmp");
    path.parent()
        .map_or(Ok(()), std::fs::create_dir_all)
        .and_then(|()| std::fs::write(&tmp, text))
        .and_then(|()| std::fs::rename(&tmp, path))
        .map_err(|e| JidrError::unexpected(format!("writing {}: {e}", path.display())))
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
    bound: Bound,
) {
    let (listener, acceptor, pin) = loop {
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
    let local = listener.local_addr().unwrap_or(addr);
    tracing::info!(addr = %local, "TLS listener on");
    *bound.lock().unwrap_or_else(PoisonError::into_inner) = Some((local, pin));
    accept_loop(daemon, listener, acceptor, limits, closing).await;
}

/// Accepts connections until the daemon closes or the task is aborted.
async fn accept_loop(
    daemon: Weak<Daemon>,
    listener: TcpListener,
    acceptor: TlsAcceptor,
    limits: TlsLimits,
    mut closing: watch::Receiver<bool>,
) {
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
async fn bind(key_file: &Path, addr: SocketAddr) -> JidrResult<(TcpListener, TlsAcceptor, Pin)> {
    let path = key_file.to_path_buf();
    let key = tokio::task::spawn_blocking(move || KeyPair::load_or_create(&path))
        .await
        .map_err(|e| JidrError::unexpected(format!("loading the TLS key: {e}")))??;
    let config = jidr_tls::server_config(&key)?;
    let listener = TcpListener::bind(addr)
        .await
        .map_err(|e| JidrError::usage(format!("cannot listen on {addr}: {e}")))?;
    Ok((listener, TlsAcceptor::from(config), key.pin()))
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
    // An unpaired connection keeps its slot until it pairs or closes, so
    // there are at most `limits.handshakes` of them.
    let slot = client.is_none().then_some(permit);
    let origin = Origin::Tls {
        peer,
        pin: pin.to_string(),
        client,
    };
    let (r, w) = tokio::io::split(tls);
    crate::server::handle_connection(daemon, Box::new(r), Box::new(w), Some(origin), slot).await;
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

    /// Writes `path` through a temp file and a rename, mode 0600 on Unix.
    fn write(&self, path: &Path) -> JidrResult<()> {
        let text = serde_json::to_string_pretty(self)
            .ctx(ErrorCode::Unexpected, "encoding clients.json")?;
        let fail = |e: std::io::Error| JidrError::unexpected(format!("{}: {e}", path.display()));
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(fail)?;
        }
        let tmp = path.with_extension("json.tmp");
        // A leftover temp file may have other permissions: start afresh.
        let _ = std::fs::remove_file(&tmp);
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        opts.open(&tmp)
            .and_then(|mut f| {
                std::io::Write::write_all(&mut f, text.as_bytes())?;
                f.sync_all()
            })
            .and_then(|()| std::fs::rename(&tmp, path))
            .map_err(fail)
    }
}

/// The paired clients, loaded from `clients.json` when the daemon starts.
#[derive(Debug)]
pub(crate) struct PairedClients {
    path: PathBuf,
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
            path: path.to_path_buf(),
            clients: Mutex::new(clients),
        }
    }

    /// Pairs the key `pin` as `wanted`, or `wanted-2`, `wanted-3`… when the
    /// name is taken, and saves `clients.json`. A key that is already paired
    /// keeps its name. A `clients.json` that can't be read is an error, never
    /// overwritten.
    pub(crate) fn add(&self, pin: &Pin, wanted: &str, now: DateTime<Utc>) -> JidrResult<String> {
        let mut clients = self.clients.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((_, name)) = clients.iter().find(|(p, _)| p == pin) {
            return Ok(name.clone());
        }
        let mut file = ClientsFile::read(&self.path)?;
        let key = pin.to_string();
        if let Some(c) = file.clients.iter().find(|c| c.pin == key) {
            clients.push((*pin, c.name.clone()));
            return Ok(c.name.clone());
        }
        let name = free_name(wanted, |n| {
            clients.iter().any(|(_, c)| c == n) || file.clients.iter().any(|c| c.name == n)
        });
        file.clients.push(PairedClient {
            name: name.clone(),
            pin: key,
            paired_at: now,
            last_seen: None,
        });
        file.write(&self.path)?;
        clients.push((*pin, name.clone()));
        Ok(name)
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
