//! A stream opened with [`Client::open_stream`](crate::Client::open_stream)
//! (D53): the frames of one `stream.open` connection, split into a reader and
//! a writer that two tasks can own.
//!
//! A stream never reconnects. When its connection breaks, the next read or
//! write fails with an `unexpected` error that names the host (`details.lost`
//! and `details.host`, like a lost call). Dropping every half of a remote
//! stream kills its `ssh`.

use std::sync::{Arc, Mutex};

use jidr_core::stream::{
    ClosePayload, Frame, FrameType, MAX_PAYLOAD, ResizePayload, StreamOpenResult, read_frame,
    write_frame,
};
use jidr_core::{JidrError, JidrResult};
use serde_json::json;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};

pub use jidr_core::stream::StreamOpenParams;

use crate::ssh::Ssh;
use crate::transport;

/// The `ssh` of a remote stream, shared by its halves: it is killed when the
/// last one drops.
type Hold = Arc<Mutex<Option<Ssh>>>;

/// What a [`StreamReader`] gets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StreamEvent {
    /// Bytes of the stream.
    Data(Vec<u8>),
    /// The stream ended: the target hung up (empty payload), a shell exited
    /// (`exit_code`) or the daemon ended it (`error`). Every later read
    /// returns the same event.
    Close(ClosePayload),
}

/// An open stream. [`split`](Self::split) it, or [`pump`](Self::pump) it into
/// a byte stream such as a `TcpStream`.
pub struct Stream {
    info: StreamOpenResult,
    reader: StreamReader,
    writer: StreamWriter,
}

impl std::fmt::Debug for Stream {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Stream")
            .field("info", &self.info)
            .finish_non_exhaustive()
    }
}

/// The reading half of a [`Stream`].
pub struct StreamReader {
    reader: BufReader<transport::Reader>,
    host: Option<String>,
    closed: Option<ClosePayload>,
    _hold: Option<Hold>,
}

/// The writing half of a [`Stream`].
pub struct StreamWriter {
    writer: transport::Writer,
    host: Option<String>,
    closed: bool,
    _hold: Option<Hold>,
}

impl Stream {
    pub(crate) fn new(
        info: StreamOpenResult,
        reader: BufReader<transport::Reader>,
        writer: transport::Writer,
        host: Option<String>,
        ssh: Option<Ssh>,
    ) -> Self {
        let hold = ssh.map(|s| Arc::new(Mutex::new(Some(s))));
        Self {
            info,
            reader: StreamReader {
                reader,
                host: host.clone(),
                closed: None,
                _hold: hold.clone(),
            },
            writer: StreamWriter {
                writer,
                host,
                closed: false,
                _hold: hold,
            },
        }
    }

    /// What the daemon answered to `stream.open`: the stream's id, kind and target.
    pub fn info(&self) -> &StreamOpenResult {
        &self.info
    }

    /// The two halves, each usable from its own task.
    pub fn split(self) -> (StreamReader, StreamWriter) {
        (self.reader, self.writer)
    }

    /// Copies bytes both ways between the stream and `io` (a `TcpStream`, say)
    /// until one side ends, and returns the stream's close. Data from the
    /// stream is written to `io`; what `io` yields is sent as data. `io`
    /// reaching its end (or failing) closes the stream, which ends it for the
    /// target too (a stream has no half-close), and returns an empty close.
    /// The stream ending shuts `io`'s write side down.
    pub async fn pump<T>(self, io: T) -> JidrResult<ClosePayload>
    where
        T: AsyncRead + AsyncWrite + Unpin,
    {
        let (mut from_io, mut to_io) = tokio::io::split(io);
        let (mut reader, mut writer) = self.split();
        let down = async {
            loop {
                match reader.next().await? {
                    StreamEvent::Data(bytes) => {
                        if to_io.write_all(&bytes).await.is_err() {
                            // `io` is gone: nobody to read the rest.
                            return Ok(ClosePayload::default());
                        }
                    }
                    StreamEvent::Close(close) => {
                        let _ = to_io.shutdown().await;
                        return Ok(close);
                    }
                }
            }
        };
        let up = async {
            let mut buf = vec![0u8; 64 * 1024];
            loop {
                match from_io.read(&mut buf).await {
                    Ok(0) | Err(_) => {
                        writer.close().await?;
                        return Ok(ClosePayload::default());
                    }
                    Ok(n) => writer.data(&buf[..n]).await?,
                }
            }
        };
        tokio::select! {
            done = down => done,
            done = up => done,
        }
    }
}

fn broke(host: Option<&str>, what: &str, e: impl std::fmt::Display) -> JidrError {
    match host {
        Some(host) => JidrError::unexpected(format!("stream to {host} {what}: {e}"))
            .with_data(json!({ "lost": true, "host": host })),
        None => JidrError::unexpected(format!("stream to the daemon {what}: {e}")),
    }
}

impl StreamReader {
    /// The next data or the close of the stream. A connection that ends
    /// without a close, or sends something that isn't a frame, is an
    /// `unexpected` error naming the host. Frames of other types are skipped.
    pub async fn next(&mut self) -> JidrResult<StreamEvent> {
        if let Some(close) = &self.closed {
            return Ok(StreamEvent::Close(close.clone()));
        }
        loop {
            let frame = match read_frame(&mut self.reader).await {
                Ok(Some(frame)) => frame,
                Ok(None) => {
                    return Err(broke(self.host.as_deref(), "broke", "the connection ended"));
                }
                Err(e) => return Err(broke(self.host.as_deref(), "broke", e)),
            };
            match frame {
                Frame {
                    ty: FrameType::Data,
                    payload,
                } => return Ok(StreamEvent::Data(payload)),
                Frame {
                    ty: FrameType::Close,
                    payload,
                } => {
                    let close = ClosePayload::parse(&payload)
                        .map_err(|e| broke(self.host.as_deref(), "sent a bad close", e))?;
                    self.closed = Some(close.clone());
                    return Ok(StreamEvent::Close(close));
                }
                _ => {}
            }
        }
    }
}

impl StreamWriter {
    /// Sends `bytes` as data frames (split at the frame limit). Nothing is
    /// sent for an empty slice.
    pub async fn data(&mut self, bytes: &[u8]) -> JidrResult<()> {
        for chunk in bytes.chunks(MAX_PAYLOAD) {
            self.send(FrameType::Data, chunk).await?;
        }
        Ok(())
    }

    /// Resizes a PTY shell's terminal.
    pub async fn resize(&mut self, rows: u16, cols: u16) -> JidrResult<()> {
        let payload = serde_json::to_vec(&ResizePayload { rows, cols })
            .map_err(|e| JidrError::unexpected(format!("encoding resize: {e}")))?;
        self.send(FrameType::Resize, &payload).await
    }

    /// Ends the stream: sends a close frame, then shuts the connection's write
    /// side. A second close does nothing.
    pub async fn close(&mut self) -> JidrResult<()> {
        if self.closed {
            return Ok(());
        }
        self.send(FrameType::Close, &[]).await?;
        self.closed = true;
        let _ = self.writer.shutdown().await;
        Ok(())
    }

    async fn send(&mut self, ty: FrameType, payload: &[u8]) -> JidrResult<()> {
        if self.closed {
            return Err(JidrError::unexpected("the stream is closed"));
        }
        write_frame(&mut self.writer, ty, payload)
            .await
            .map_err(|e| broke(self.host.as_deref(), "broke", e))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_halves_move_to_other_tasks() {
        fn assert_send<T: Send + 'static>() {}
        assert_send::<StreamReader>();
        assert_send::<StreamWriter>();
        assert_send::<Stream>();
    }
}
