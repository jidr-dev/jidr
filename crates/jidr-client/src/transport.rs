//! The byte stream under the protocol (D54): a Unix socket, or a named pipe
//! on Windows (ADR-0005). The NDJSON on top is the same everywhere.

use std::io;

use jidr_core::Endpoint;
use tokio::io::{AsyncRead, AsyncWrite};

/// The reading half of a daemon connection.
pub type Reader = Box<dyn AsyncRead + Send + Unpin>;
/// The writing half of a daemon connection.
pub type Writer = Box<dyn AsyncWrite + Send + Unpin>;

/// Opens a connection to the daemon at `endpoint`. A missing daemon is
/// `NotFound` or `ConnectionRefused`.
pub async fn connect(endpoint: &Endpoint) -> io::Result<(Reader, Writer)> {
    match endpoint {
        #[cfg(unix)]
        Endpoint::Unix(path) => {
            let (r, w) = tokio::net::UnixStream::connect(path).await?.into_split();
            Ok((Box::new(r), Box::new(w)))
        }
        #[cfg(windows)]
        Endpoint::Pipe(name) => {
            let pipe = open_pipe(name).await?;
            let (r, w) = tokio::io::split(pipe);
            Ok((Box::new(r), Box::new(w)))
        }
        #[allow(unreachable_patterns)]
        other => Err(io::Error::new(
            io::ErrorKind::Unsupported,
            format!("{other} isn't a daemon endpoint on this OS"),
        )),
    }
}

/// Opens the pipe, waiting briefly while every instance is busy (the daemon
/// creates the next instance right after it accepts one).
#[cfg(windows)]
async fn open_pipe(name: &str) -> io::Result<tokio::net::windows::named_pipe::NamedPipeClient> {
    use std::time::Duration;
    use tokio::net::windows::named_pipe::ClientOptions;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    loop {
        match ClientOptions::new().open(name) {
            Err(e)
                if e.raw_os_error() == Some(jidr_core::paths::ERROR_PIPE_BUSY)
                    && tokio::time::Instant::now() < deadline =>
            {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            other => return other,
        }
    }
}
