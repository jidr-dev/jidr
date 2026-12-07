//! The `shell` and `physical.shell` targets (D53): the daemon runs
//! `adb -s <serial> shell [-t] [command]`, under a PTY it opens (no command,
//! or `tty: true`) or on plain pipes. Unix only (`crate::pty`).

use std::io;
use std::os::unix::process::ExitStatusExt;
use std::process::{ExitStatus, Stdio};
use std::sync::Arc;

use jidr_adb::Adb;
use jidr_core::provider::DaemonContext;
use jidr_core::stream::{
    Frame, FrameType, ResizePayload, StreamOpenParams, read_frame, write_frame,
};
use jidr_core::{JidrError, JidrResult};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::process::{Child, ChildStderr, ChildStdin, ChildStdout, Command};
use tokio::sync::watch;

use super::{CHUNK, End, Prepared, finish};
use crate::Daemon;
use crate::pty::Pty;
use crate::transport::Writer;

/// The PTY's size when the client names none.
const DEFAULT_ROWS: u16 = 24;
const DEFAULT_COLS: u16 = 80;

/// What adb gets as `TERM` under a PTY: the daemon, often a service, has none.
const TERM: &str = "xterm-256color";

/// A running adb shell and the two ends the stream copies to and from.
#[derive(Debug)]
pub(crate) struct Shell {
    child: Child,
    input: Input,
    output: Output,
}

#[derive(Debug)]
enum Input {
    Tty(Arc<Pty>),
    Pipe(ChildStdin),
}

#[derive(Debug)]
enum Output {
    Tty(Arc<Pty>),
    /// stdout and stderr, each until its end.
    Pipes {
        stdout: Option<ChildStdout>,
        stderr: Option<ChildStderr>,
    },
}

impl Daemon {
    /// Starts `adb shell` for a `shell` (a running emulator) or
    /// `physical.shell` (a ready phone's serial) target.
    pub(super) async fn shell_prepare(&self, p: &StreamOpenParams) -> JidrResult<Prepared> {
        let (rows, cols) = (
            p.rows.unwrap_or(DEFAULT_ROWS),
            p.cols.unwrap_or(DEFAULT_COLS),
        );
        if rows == 0 || cols == 0 {
            return Err(JidrError::usage("rows and cols must be 1 or more"));
        }
        let adb = Adb::new(self.state.adb_path()?);
        let serial = if p.target == "shell" {
            let device = self.state.device(&p.device).await?;
            let info = self
                .state
                .instance(device.id)
                .ok_or_else(|| JidrError::not_found("device is not running; start it first"))?;
            self.state.touch(device.id);
            info.adb_serial
        } else {
            crate::physical::ready_serial(&adb, &p.device)
                .await
                .ok_or_else(|| {
                    JidrError::not_found(format!("no ready phone with serial {}", p.device))
                })?
        };
        let tty = p.tty.unwrap_or(p.command.is_none());
        let mut cmd = Command::new(adb.bin());
        cmd.arg("-s").arg(&serial).arg("shell");
        if tty && p.command.is_some() {
            cmd.arg("-t");
        }
        if let Some(command) = &p.command {
            cmd.arg(command);
        }
        let cannot_run = |e: io::Error| {
            JidrError::sdk(format!("cannot run adb at {}: {e}", adb.bin().display()))
        };
        let shell = if tty {
            cmd.env("TERM", TERM);
            let (child, pty) = Pty::spawn(cmd, rows, cols).map_err(cannot_run)?;
            let pty = Arc::new(pty);
            Shell {
                child,
                input: Input::Tty(pty.clone()),
                output: Output::Tty(pty),
            }
        } else {
            cmd.stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .kill_on_drop(true);
            let mut child = cmd.spawn().map_err(cannot_run)?;
            let (Some(stdin), Some(stdout), Some(stderr)) =
                (child.stdin.take(), child.stdout.take(), child.stderr.take())
            else {
                return Err(JidrError::unexpected("adb shell has no pipes"));
            };
            Shell {
                child,
                input: Input::Pipe(stdin),
                output: Output::Pipes {
                    stdout: Some(stdout),
                    stderr: Some(stderr),
                },
            }
        };
        Ok(Prepared::Shell(Box::new(shell)))
    }
}

impl Input {
    async fn write_all(&mut self, bytes: &[u8]) -> io::Result<()> {
        match self {
            Self::Tty(pty) => pty.write_all(bytes).await,
            Self::Pipe(stdin) => stdin.write_all(bytes).await,
        }
    }

    /// A terminal's new size; a plain pipe has none.
    fn resize(&self, rows: u16, cols: u16, pid: Option<u32>) -> io::Result<()> {
        match self {
            Self::Tty(pty) => pty.resize(rows, cols, pid),
            Self::Pipe(_) => Ok(()),
        }
    }
}

impl Output {
    /// The next bytes of the shell's output; `Ok(0)` once all of it was read.
    async fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self {
            Self::Tty(pty) => pty.read(buf).await,
            Self::Pipes { stdout, stderr } => {
                let mut err_buf = [0u8; 4096];
                loop {
                    let n = tokio::select! {
                        r = read_pipe(stdout, buf), if stdout.is_some() => r?,
                        r = read_pipe(stderr, &mut err_buf), if stderr.is_some() => {
                            // stderr is rare and short: it goes out as it comes.
                            let n = r?;
                            buf[..n].copy_from_slice(&err_buf[..n]);
                            n
                        }
                        else => return Ok(0),
                    };
                    // A pipe that ended reads 0: the other one may go on.
                    if n > 0 {
                        return Ok(n);
                    }
                }
            }
        }
    }
}

/// Reads from an open pipe; at its end the pipe is dropped, so the caller's
/// `select!` stops polling it.
async fn read_pipe<P: AsyncRead + Unpin>(
    pipe: &mut Option<P>,
    buf: &mut [u8],
) -> io::Result<usize> {
    let Some(p) = pipe.as_mut() else {
        return Ok(0);
    };
    let n = p.read(buf).await;
    if matches!(n, Ok(0) | Err(_)) {
        *pipe = None;
    }
    n
}

/// A shell's exit code; a process ended by a signal is `128 + signal`.
fn exit_code(status: io::Result<ExitStatus>) -> Option<i32> {
    let status = status.ok()?;
    status.code().or_else(|| status.signal().map(|s| 128 + s))
}

pub(super) async fn serve<R: AsyncRead + Unpin>(
    shell: Box<Shell>,
    reader: &mut R,
    writer: &mut Writer,
    closing: &mut watch::Receiver<bool>,
) {
    let Shell {
        mut child,
        mut input,
        mut output,
    } = *shell;
    let pid = child.id();
    // Client to shell: data frames are keystrokes or stdin, resize frames
    // change the terminal.
    let up = async {
        let mut writable = true;
        loop {
            match read_frame(reader).await {
                Ok(Some(Frame {
                    ty: FrameType::Data,
                    payload,
                })) => {
                    // A shell that is gone is told by `down`, with its exit code.
                    if writable && input.write_all(&payload).await.is_err() {
                        writable = false;
                    }
                }
                Ok(Some(
                    frame @ Frame {
                        ty: FrameType::Resize,
                        ..
                    },
                )) => match frame.parse_json::<ResizePayload>() {
                    Ok(size) if size.rows > 0 && size.cols > 0 => {
                        let _ = input.resize(size.rows, size.cols, pid);
                    }
                    _ => return End::Invalid("a resize frame needs rows and cols".into()),
                },
                Ok(Some(Frame {
                    ty: FrameType::Close,
                    ..
                }))
                | Ok(None) => return End::Client,
                Ok(Some(_)) => {}
                Err(e) if e.kind() == io::ErrorKind::InvalidData => {
                    return End::Invalid(e.to_string());
                }
                Err(_) => return End::Client,
            }
        }
    };
    // Shell to client: every byte it printed goes out before the exit code.
    let down = async {
        let mut buf = vec![0u8; CHUNK];
        loop {
            match output.read(&mut buf).await {
                Ok(0) => break,
                Ok(n) => {
                    if write_frame(writer, FrameType::Data, &buf[..n])
                        .await
                        .is_err()
                    {
                        return End::ClientGone;
                    }
                }
                Err(_) => {
                    let _ = child.start_kill();
                    break;
                }
            }
        }
        End::Target(exit_code(child.wait().await))
    };
    let end = tokio::select! {
        e = up => e,
        e = down => e,
        _ = closing.wait_for(|c| *c) => End::Stopping,
    };
    // Ending early drops the child: adb is killed with it.
    finish(end, writer).await;
}
