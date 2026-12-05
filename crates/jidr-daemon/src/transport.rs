//! The daemon's listener (D54, ADR-0005): a Unix socket (mode 0600), or on
//! Windows a named pipe only the current user can open. The NDJSON protocol
//! on top is the same everywhere.
//!
//! Depends only on `jidr-core`, tokio and the OS, so it can be type-checked
//! for Windows on a Mac without the daemon's C dependencies.

use std::io;

use jidr_core::{Endpoint, ErrorCode, JidrError, JidrResult, ResultExt};
use tokio::io::{AsyncRead, AsyncWrite};

#[cfg(windows)]
pub mod pipe_security;

/// The reading half of a client connection.
pub type Reader = Box<dyn AsyncRead + Send + Unpin>;
/// The writing half of a client connection.
pub type Writer = Box<dyn AsyncWrite + Send + Unpin>;

/// macOS limits Unix socket paths to 104 bytes.
#[cfg(unix)]
const MAX_SOCKET_PATH: usize = 100;

/// Accepts client connections at the daemon's [`Endpoint`].
pub struct Listener {
    inner: Inner,
}

enum Inner {
    #[cfg(unix)]
    Unix(tokio::net::UnixListener),
    #[cfg(windows)]
    Pipe {
        name: String,
        security: pipe_security::OwnerOnly,
        /// The instance waiting for the next client.
        next: tokio::net::windows::named_pipe::NamedPipeServer,
    },
}

impl std::fmt::Debug for Listener {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Listener").finish_non_exhaustive()
    }
}

impl Listener {
    /// Starts listening. Fails with `busy` if another daemon is listening at
    /// `endpoint`; a stale Unix socket is replaced.
    pub fn bind(endpoint: &Endpoint) -> JidrResult<Self> {
        match endpoint {
            #[cfg(unix)]
            Endpoint::Unix(path) => bind_unix(path),
            #[cfg(windows)]
            Endpoint::Pipe(name) => bind_pipe(name),
            #[allow(unreachable_patterns)]
            other => Err(JidrError::usage(format!(
                "{other} isn't a daemon endpoint on this OS"
            ))),
        }
    }

    /// Waits for the next client.
    pub async fn accept(&mut self) -> io::Result<(Reader, Writer)> {
        match &mut self.inner {
            #[cfg(unix)]
            Inner::Unix(listener) => {
                let (stream, _) = listener.accept().await?;
                let (r, w) = stream.into_split();
                Ok((Box::new(r), Box::new(w)))
            }
            #[cfg(windows)]
            Inner::Pipe {
                name,
                security,
                next,
            } => {
                next.connect().await?;
                // A new instance before handing this one off, so there is
                // always one listening (clients that find none get NotFound).
                let fresh = security.create(&pipe_options(false), name)?;
                let connected = std::mem::replace(next, fresh);
                let (r, w) = tokio::io::split(connected);
                Ok((Box::new(r), Box::new(w)))
            }
        }
    }

    /// The waiting pipe instance's DACL as SDDL (tests of D54's "only the
    /// current user").
    #[cfg(windows)]
    pub fn pipe_dacl(&self) -> io::Result<String> {
        let Inner::Pipe { next, .. } = &self.inner;
        pipe_security::dacl_of(next)
    }
}

#[cfg(unix)]
fn bind_unix(path: &std::path::Path) -> JidrResult<Listener> {
    if path.as_os_str().len() > MAX_SOCKET_PATH {
        return Err(JidrError::usage(format!(
            "socket path is too long for a Unix socket ({} bytes): {}",
            path.as_os_str().len(),
            path.display()
        )));
    }
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)
            .ctx(ErrorCode::Unexpected, format!("creating {}", dir.display()))?;
    }
    if path.exists() {
        if std::os::unix::net::UnixStream::connect(path).is_ok() {
            return Err(JidrError::busy(format!(
                "another Jidr daemon is listening on {}",
                path.display()
            )));
        }
        std::fs::remove_file(path).ctx(ErrorCode::Unexpected, "removing stale socket")?;
    }
    let listener = tokio::net::UnixListener::bind(path)
        .ctx(ErrorCode::Unexpected, format!("binding {}", path.display()))?;
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
            .ctx(ErrorCode::Unexpected, "setting socket permissions")?;
    }
    Ok(Listener {
        inner: Inner::Unix(listener),
    })
}

#[cfg(windows)]
fn pipe_options(first: bool) -> tokio::net::windows::named_pipe::ServerOptions {
    let mut opts = tokio::net::windows::named_pipe::ServerOptions::new();
    opts.first_pipe_instance(first).reject_remote_clients(true);
    opts
}

#[cfg(windows)]
fn bind_pipe(name: &str) -> JidrResult<Listener> {
    let security = pipe_security::OwnerOnly::for_current_user().ctx(
        ErrorCode::Unexpected,
        "building the pipe's security descriptor",
    )?;
    // `first_pipe_instance` refuses to create the pipe if any instance of it
    // exists: that is "another daemon is listening".
    let next = security
        .create(&pipe_options(true), name)
        .map_err(|e| match e.kind() {
            io::ErrorKind::PermissionDenied => {
                JidrError::busy(format!("another Jidr daemon is listening on {name}"))
            }
            _ => JidrError::unexpected(format!("creating the pipe {name}: {e}")),
        })?;
    Ok(Listener {
        inner: Inner::Pipe {
            name: name.to_string(),
            security,
            next,
        },
    })
}
