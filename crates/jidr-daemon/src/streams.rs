//! `stream.open` (D53): a connection that turns into binary frames after its
//! answer ([`jidr_core::stream`]). The `pipe` kind has the `adb` target
//! (frames in, bytes to the emulator's adb port, and back) and the `shell`
//! and `physical.shell` targets (an `adb shell`, in `shell`).

use std::io;

use jidr_core::provider::{DaemonContext, parse_params};
use jidr_core::stream::{
    ClosePayload, Frame, FrameType, StreamOpenParams, StreamOpenResult, read_frame, write_frame,
};
use jidr_core::{JidrError, JidrResult};
use serde_json::Value;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::watch;
use uuid::Uuid;

use crate::Daemon;
use crate::audit::RemoteConn;
use crate::transport::Writer;

#[cfg(unix)]
mod shell;

/// The method name of the connection-scoped request.
pub(crate) const STREAM_OPEN: &str = "stream.open";

/// Bytes read from the target at a time (well under the frame limit).
const CHUNK: usize = 64 * 1024;

/// A stream that passed `stream.open`'s checks and is ready to run.
#[derive(Debug)]
pub(crate) enum Prepared {
    /// A TCP connection to the emulator's adb port.
    Adb(TcpStream),
    /// A running `adb shell` (Linux and macOS daemons only).
    #[cfg(unix)]
    Shell(Box<shell::Shell>),
}

/// How a running stream ended.
enum End {
    /// The client sent `close` or hung up.
    Client,
    /// The client sent a frame the daemon refuses (unknown type, too long).
    Invalid(String),
    /// The target closed or failed: the client is told with a `close` frame,
    /// carrying a shell's exit code.
    Target(Option<i32>),
    /// Writing to the client failed: nobody to tell.
    ClientGone,
    /// The daemon is stopping.
    Stopping,
}

impl Daemon {
    /// Checks `stream.open`'s params and connects the target, without
    /// touching the connection. A remote connection's open is audited.
    pub(crate) async fn stream_prepare(
        &self,
        conn: u64,
        remote: Option<&RemoteConn>,
        params: Value,
    ) -> JidrResult<(StreamOpenResult, Prepared)> {
        let p: StreamOpenParams = parse_params(params)?;
        match p.kind.as_str() {
            "pipe" => {}
            "screen" => {
                return Err(JidrError::usage(
                    "stream kind \"screen\" is not available yet",
                ));
            }
            other => {
                return Err(JidrError::usage(format!(
                    "unknown stream kind \"{other}\"; use \"pipe\""
                )));
            }
        }
        let prepared = match p.target.as_str() {
            "adb" => {
                if p.command.is_some() || p.tty.is_some() || p.rows.is_some() || p.cols.is_some() {
                    return Err(JidrError::usage(
                        "command, tty, rows and cols are for shell targets, not \"adb\"",
                    ));
                }
                self.adb_pipe(&p.device).await?
            }
            #[cfg(unix)]
            "shell" | "physical.shell" => self.shell_prepare(&p).await?,
            #[cfg(not(unix))]
            "shell" | "physical.shell" => {
                return Err(JidrError::usage("shell streams need a Linux or macOS host"));
            }
            other => {
                return Err(JidrError::usage(format!(
                    "unknown stream target \"{other}\"; use \"adb\", \"shell\" or \"physical.shell\""
                )));
            }
        };
        if let Some(r) = remote {
            self.audit.stream(conn, r, &p.target, &p.device);
        }
        Ok((
            StreamOpenResult {
                stream: Uuid::new_v4().to_string(),
                kind: p.kind,
                target: p.target,
            },
            prepared,
        ))
    }

    /// Connects to the adb port of a running emulator: the one its instance
    /// reports, never `console + 1` by assumption.
    async fn adb_pipe(&self, selector: &str) -> JidrResult<Prepared> {
        let device = self.state.device(selector).await?;
        let info = self
            .state
            .instance(device.id)
            .ok_or_else(|| JidrError::not_found("device is not running; start it first"))?;
        self.state.touch(device.id);
        let tcp = TcpStream::connect(("127.0.0.1", info.adb_port))
            .await
            .map_err(|e| {
                JidrError::unexpected(format!(
                    "couldn't reach {}'s adb port {}: {e}",
                    device.name, info.adb_port
                ))
            })?;
        Ok(Prepared::Adb(tcp))
    }
}

/// Runs a prepared stream until either side ends it, the connection fails
/// or the daemon stops; the caller then closes the connection.
pub(crate) async fn serve<R: AsyncRead + Unpin>(
    prepared: Prepared,
    reader: &mut R,
    writer: &mut Writer,
    closing: &mut watch::Receiver<bool>,
) {
    match prepared {
        Prepared::Adb(tcp) => adb_pipe(tcp, reader, writer, closing).await,
        #[cfg(unix)]
        Prepared::Shell(shell) => shell::serve(shell, reader, writer, closing).await,
    }
}

async fn adb_pipe<R: AsyncRead + Unpin>(
    tcp: TcpStream,
    reader: &mut R,
    writer: &mut Writer,
    closing: &mut watch::Receiver<bool>,
) {
    let (mut from_target, mut to_target) = tcp.into_split();
    // Client to target: data frames become bytes.
    let up = async {
        loop {
            match read_frame(reader).await {
                Ok(Some(Frame {
                    ty: FrameType::Data,
                    payload,
                })) => {
                    if to_target.write_all(&payload).await.is_err() {
                        return End::Target(None);
                    }
                }
                Ok(Some(Frame {
                    ty: FrameType::Close,
                    ..
                }))
                | Ok(None) => return End::Client,
                // A pipe has no use for input or resize frames.
                Ok(Some(_)) => {}
                Err(e) if e.kind() == io::ErrorKind::InvalidData => {
                    return End::Invalid(e.to_string());
                }
                Err(_) => return End::Client,
            }
        }
    };
    // Target to client: bytes become data frames.
    let down = async {
        let mut buf = vec![0u8; CHUNK];
        loop {
            match from_target.read(&mut buf).await {
                Ok(0) | Err(_) => return End::Target(None),
                Ok(n) => {
                    if write_frame(writer, FrameType::Data, &buf[..n])
                        .await
                        .is_err()
                    {
                        return End::ClientGone;
                    }
                }
            }
        }
    };
    let end = tokio::select! {
        e = up => e,
        e = down => e,
        _ = closing.wait_for(|c| *c) => End::Stopping,
    };
    finish(end, writer).await;
}

/// Tells the client how the stream ended, when it is still there to hear it.
async fn finish(end: End, writer: &mut Writer) {
    let payload = match end {
        End::Target(exit_code) => ClosePayload {
            exit_code,
            ..ClosePayload::default()
        },
        End::Invalid(error) => ClosePayload {
            error: Some(error),
            ..ClosePayload::default()
        },
        End::Stopping => ClosePayload {
            error: Some("the daemon is stopping".into()),
            ..ClosePayload::default()
        },
        End::Client | End::ClientGone => return,
    };
    if let Ok(frame) = Frame::json(FrameType::Close, &payload) {
        let _ = write_frame(writer, FrameType::Close, &frame.payload).await;
    }
}
