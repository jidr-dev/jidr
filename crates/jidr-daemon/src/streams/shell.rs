//! The `shell` and `physical.shell` targets (D53): the daemon runs
//! `adb -s <serial> shell [-t] [command]`, under a PTY it opens (no command
//! with `tty` unset, or `tty: true`) or on plain pipes. A command on plain
//! pipes gets no stdin. Unix only (`crate::pty`).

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
use uuid::Uuid;

use super::{CHUNK, End, finish, race};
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
    /// A command on plain pipes: adb's stdin is `/dev/null`, so a command
    /// that reads it sees the end at once; data frames are ignored.
    Closed,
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
    /// `physical.shell` (a ready phone's serial) target. Also the Jidr device
    /// it runs on, for the `shell` target.
    pub(super) async fn shell_prepare(
        &self,
        p: &StreamOpenParams,
    ) -> JidrResult<(Shell, Option<Uuid>)> {
        let (rows, cols) = (
            p.rows.unwrap_or(DEFAULT_ROWS),
            p.cols.unwrap_or(DEFAULT_COLS),
        );
        if rows == 0 || cols == 0 {
            return Err(JidrError::usage("rows and cols must be 1 or more"));
        }
        let adb = Adb::new(self.state.adb_path()?);
        let (serial, device) = if p.target == "shell" {
            let device = self.state.device(&p.device).await?;
            let info = self
                .state
                .instance(device.id)
                .ok_or_else(|| JidrError::not_found("device is not running; start it first"))?;
            self.state.touch(device.id);
            (info.adb_serial, Some(device.id))
        } else {
            let serial = crate::physical::ready_serial(self.state.clone(), &p.device).await?;
            (serial, None)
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
            // The protocol has no half-close, so a client can't end a command's
            // stdin: a command gets none. A shell without a command on plain
            // pipes (a script's stdin) keeps its pipe.
            let has_stdin = p.command.is_none();
            cmd.stdin(if has_stdin {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
            let mut child = cmd.spawn().map_err(cannot_run)?;
            let stdin = child.stdin.take();
            let (Some(stdout), Some(stderr)) = (child.stdout.take(), child.stderr.take()) else {
                return Err(JidrError::unexpected("adb shell has no pipes"));
            };
            Shell {
                child,
                input: stdin.map_or(Input::Closed, Input::Pipe),
                output: Output::Pipes {
                    stdout: Some(stdout),
                    stderr: Some(stderr),
                },
            }
        };
        Ok((shell, device))
    }
}

impl Input {
    async fn write_all(&mut self, bytes: &[u8]) -> io::Result<()> {
        match self {
            Self::Tty(pty) => pty.write_all(bytes).await,
            Self::Pipe(stdin) => stdin.write_all(bytes).await,
            Self::Closed => Ok(()),
        }
    }

    /// A terminal's new size; a plain pipe has none.
    fn resize(&self, rows: u16, cols: u16, pid: Option<u32>) -> io::Result<()> {
        match self {
            Self::Tty(pty) => pty.resize(rows, cols, pid),
            Self::Pipe(_) | Self::Closed => Ok(()),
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
    shell: Shell,
    reader: &mut R,
    writer: &mut Writer,
    closing: &mut watch::Receiver<bool>,
) {
    let Shell {
        mut child,
        mut input,
        mut output,
    } = shell;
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
    // Shell to client: every byte it printed goes out before the exit code. A
    // frame in progress is finished before the stream stops (see `race`).
    let (stop, mut stopped) = watch::channel(false);
    let down = async {
        let mut buf = vec![0u8; CHUNK];
        loop {
            let read = tokio::select! {
                biased;
                _ = stopped.wait_for(|s| *s) => return End::Client,
                r = output.read(&mut buf) => r,
            };
            match read {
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
    let end = race(up, down, stop, closing).await;
    // Ending early drops the child: adb is killed with it.
    if let Some(end) = end {
        finish(end, writer).await;
    }
}
