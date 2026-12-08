//! Binary frames of a `stream.open` connection (D53).
//!
//! After the JSON-RPC answer to `stream.open`, the connection carries only
//! frames, both ways. A frame is a 4-byte big-endian length of what follows
//! (the type byte plus the payload), a 1-byte type, then the payload. A
//! payload is at most [`MAX_PAYLOAD`] bytes. The header is fixed for every
//! stream kind; changing it needs a protocol changelog row.

use std::io;

use schemars::JsonSchema;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

/// The largest payload of one frame: 1 MiB.
pub const MAX_PAYLOAD: usize = 1024 * 1024;

/// The type byte of a frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum FrameType {
    /// Bytes of the stream, both ways.
    Data = 1,
    /// Client to server: input events of a screen stream (phase 2).
    Input = 2,
    /// Client to server: a [`ResizePayload`] as JSON.
    Resize = 3,
    /// Either way: a [`ClosePayload`] as JSON, possibly empty.
    Close = 4,
}

impl FrameType {
    /// The type for a wire byte, `None` when it is unknown.
    pub fn from_byte(byte: u8) -> Option<Self> {
        match byte {
            1 => Some(Self::Data),
            2 => Some(Self::Input),
            3 => Some(Self::Resize),
            4 => Some(Self::Close),
            _ => None,
        }
    }
}

/// One frame read from a stream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame {
    pub ty: FrameType,
    pub payload: Vec<u8>,
}

impl Frame {
    pub fn new(ty: FrameType, payload: Vec<u8>) -> Self {
        Self { ty, payload }
    }

    /// A frame whose payload is `value` as JSON.
    pub fn json<T: Serialize>(ty: FrameType, value: &T) -> io::Result<Self> {
        let payload = serde_json::to_vec(value).map_err(io::Error::other)?;
        Ok(Self { ty, payload })
    }

    /// The payload parsed as JSON; `InvalidData` when it isn't a `T`.
    pub fn parse_json<T: DeserializeOwned>(&self) -> io::Result<T> {
        serde_json::from_slice(&self.payload)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
    }
}

/// Params of `stream.open`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct StreamOpenParams {
    /// `pipe` (screen streams come in a later phase).
    pub kind: String,
    /// For a pipe: `adb`, `shell` or `physical.shell`.
    pub target: String,
    /// The emulator, or the USB phone's serial for `physical.shell`.
    pub device: String,
    /// A shell's command; without one the shell is interactive.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    /// Run the shell under a PTY; the default is a PTY when there is no command.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tty: Option<bool>,
    /// The PTY's size in rows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rows: Option<u16>,
    /// The PTY's size in columns.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cols: Option<u16>,
}

/// Result of `stream.open`; the connection carries frames after its line.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct StreamOpenResult {
    /// The stream's id.
    pub stream: String,
    pub kind: String,
    pub target: String,
}

/// Payload of a [`FrameType::Resize`] frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ResizePayload {
    pub rows: u16,
    pub cols: u16,
}

/// Payload of a [`FrameType::Close`] frame.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ClosePayload {
    /// A shell's exit code.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    /// Why the stream ended, when it ended on an error.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl ClosePayload {
    /// Parses a close frame's payload; an empty payload is the default.
    pub fn parse(payload: &[u8]) -> io::Result<Self> {
        if payload.is_empty() {
            return Ok(Self::default());
        }
        serde_json::from_slice(payload).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
    }
}

fn invalid(message: String) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

/// Reads one frame. `Ok(None)` when the stream ends before a header (a clean
/// end). `UnexpectedEof` when it ends inside a frame; `InvalidData` for a
/// length of 0 or over `MAX_PAYLOAD + 1`, or an unknown type, in which case
/// the payload is not read.
pub async fn read_frame<R: AsyncRead + Unpin>(reader: &mut R) -> io::Result<Option<Frame>> {
    let mut header = [0u8; 4];
    let mut filled = 0;
    while filled < header.len() {
        let n = reader.read(&mut header[filled..]).await?;
        if n == 0 {
            if filled == 0 {
                return Ok(None);
            }
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        filled += n;
    }
    let len = u32::from_be_bytes(header) as usize;
    if len == 0 {
        return Err(invalid("frame without a type byte".into()));
    }
    if len > MAX_PAYLOAD + 1 {
        return Err(invalid(format!(
            "frame of {} bytes, more than the {MAX_PAYLOAD} byte limit",
            len - 1
        )));
    }
    let mut byte = [0u8; 1];
    reader.read_exact(&mut byte).await?;
    let ty = FrameType::from_byte(byte[0])
        .ok_or_else(|| invalid(format!("unknown frame type {}", byte[0])))?;
    let mut payload = vec![0u8; len - 1];
    reader.read_exact(&mut payload).await?;
    Ok(Some(Frame { ty, payload }))
}

/// Writes one frame and flushes. `InvalidInput` when the payload is over
/// [`MAX_PAYLOAD`].
pub async fn write_frame<W: AsyncWrite + Unpin>(
    writer: &mut W,
    ty: FrameType,
    payload: &[u8],
) -> io::Result<()> {
    if payload.len() > MAX_PAYLOAD {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "payload of {} bytes, more than {MAX_PAYLOAD}",
                payload.len()
            ),
        ));
    }
    let len = (payload.len() + 1) as u32;
    let mut head = [0u8; 5];
    head[..4].copy_from_slice(&len.to_be_bytes());
    head[4] = ty as u8;
    writer.write_all(&head).await?;
    writer.write_all(payload).await?;
    writer.flush().await
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn roundtrip(ty: FrameType, payload: &[u8]) -> Frame {
        let mut wire = Vec::new();
        write_frame(&mut wire, ty, payload).await.unwrap();
        assert_eq!(wire.len(), 5 + payload.len());
        let mut reader = wire.as_slice();
        let frame = read_frame(&mut reader).await.unwrap().unwrap();
        assert!(read_frame(&mut reader).await.unwrap().is_none());
        frame
    }

    #[tokio::test]
    async fn every_type_round_trips() {
        for ty in [
            FrameType::Data,
            FrameType::Input,
            FrameType::Resize,
            FrameType::Close,
        ] {
            let frame = roundtrip(ty, b"hello").await;
            assert_eq!(frame, Frame::new(ty, b"hello".to_vec()));
        }
        assert_eq!(
            roundtrip(FrameType::Close, b"").await,
            Frame::new(FrameType::Close, Vec::new())
        );
        let big = vec![7u8; MAX_PAYLOAD];
        assert_eq!(roundtrip(FrameType::Data, &big).await.payload, big);
    }

    #[tokio::test]
    async fn header_is_big_endian_length_then_type() {
        let mut wire = Vec::new();
        write_frame(&mut wire, FrameType::Resize, b"ab")
            .await
            .unwrap();
        assert_eq!(wire, [0, 0, 0, 3, 3, b'a', b'b']);
    }

    #[tokio::test]
    async fn oversize_write_is_refused() {
        let mut wire = Vec::new();
        let err = write_frame(&mut wire, FrameType::Data, &vec![0; MAX_PAYLOAD + 1])
            .await
            .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
        assert!(wire.is_empty());
    }

    #[tokio::test]
    async fn oversize_length_is_an_error_without_reading_the_payload() {
        let mut wire = ((MAX_PAYLOAD + 2) as u32).to_be_bytes().to_vec();
        wire.push(1);
        let mut reader = wire.as_slice();
        let err = read_frame(&mut reader).await.unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        // Only the 4 header bytes were consumed.
        assert_eq!(reader.len(), 1);
    }

    #[tokio::test]
    async fn zero_length_is_an_error() {
        let wire = [0u8; 4];
        let err = read_frame(&mut wire.as_slice()).await.unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    }

    #[tokio::test]
    async fn unknown_type_is_an_error_without_reading_the_payload() {
        for ty in [0u8, 5, 255] {
            let wire = [0, 0, 0, 4, ty, 1, 2, 3];
            let mut reader = wire.as_slice();
            let err = read_frame(&mut reader).await.unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::InvalidData);
            assert_eq!(reader.len(), 3);
        }
    }

    #[tokio::test]
    async fn eof_mid_frame_is_an_error_and_eof_before_a_header_is_clean() {
        assert!(read_frame(&mut [].as_slice()).await.unwrap().is_none());
        for wire in [vec![0u8, 0], vec![0, 0, 0, 5], vec![0, 0, 0, 5, 1, 9, 9]] {
            let err = read_frame(&mut wire.as_slice()).await.unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::UnexpectedEof, "{wire:?}");
        }
    }

    #[test]
    fn json_payloads_round_trip() {
        let frame = Frame::json(FrameType::Resize, &ResizePayload { rows: 24, cols: 80 }).unwrap();
        let got: ResizePayload = frame.parse_json().unwrap();
        assert_eq!(got, ResizePayload { rows: 24, cols: 80 });
        assert_eq!(ClosePayload::parse(b"").unwrap(), ClosePayload::default());
        let close = ClosePayload::parse(br#"{"exit_code":3}"#).unwrap();
        assert_eq!(close.exit_code, Some(3));
        assert!(ClosePayload::parse(b"nope").is_err());
    }

    #[test]
    fn open_params_reject_unknown_fields_and_skip_unset_ones() {
        let p: StreamOpenParams =
            serde_json::from_str(r#"{"kind":"pipe","target":"adb","device":"d"}"#).unwrap();
        assert_eq!(
            serde_json::to_string(&p).unwrap(),
            r#"{"kind":"pipe","target":"adb","device":"d"}"#
        );
        assert!(
            serde_json::from_str::<StreamOpenParams>(
                r#"{"kind":"pipe","target":"adb","device":"d","x":1}"#
            )
            .is_err()
        );
    }
}
