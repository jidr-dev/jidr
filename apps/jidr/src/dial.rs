//! `jidr daemon dial`: what `ssh host jidr daemon dial` runs on a server (D53).
//! It writes one `dial` line, then copies bytes between stdin/stdout and the
//! local daemon's endpoint, starting the daemon when none answers. Nothing is
//! parsed after the first line, and nothing but the daemon's bytes goes to
//! stdout: errors go to stderr, even with `--json`.
//!
//! Run from an `ssh` session (`SSH_CONNECTION` or `SSH_CLIENT` is set), the
//! environment may hold the client's own variables: an sshd with `AcceptEnv
//! JIDR_*` lets them through. So there `dial` honours no program override
//! (`JIDR_DAEMON_BIN`, `JIDR_LAUNCHCTL`): the daemon it starts is this very
//! `jidr`, and that daemon gets no `JIDR_*` variable but `JIDR_HOME`
//! (GAPS RF29). The variables can't say where they came from, so an
//! override a server's own forced command sets is ignored there too; tests
//! need none, since their daemon is already running when `dial` connects.

use std::io::{Read, Write};
use std::time::Duration;

use jidr_client::{SpawnOptions, connect_raw, spawn_daemon};
use jidr_core::rpc::DIAL_METHOD;
use jidr_core::{JidrError, JidrPaths, JidrResult};
use serde_json::{Map, Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::mpsc;

/// How long to wait for the daemon to close after stdin closed.
const CLOSE_WAIT: Duration = Duration::from_secs(5);
#[cfg(target_os = "macos")]
use crate::server::{LAUNCHCTL_ENV, LAUNCHD_LABEL, home_uid};

pub fn main() -> u8 {
    let rt = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => return fail(&JidrError::unexpected(format!("tokio runtime: {e}"))),
    };
    match rt.block_on(run()) {
        Ok(()) => 0,
        Err(e) => fail(&e),
    }
}

fn fail(e: &JidrError) -> u8 {
    eprintln!("error: {}", e.message);
    e.code.exit_code()
}

async fn run() -> JidrResult<()> {
    let paths = JidrPaths::discover()?;
    let (mut daemon_rx, mut daemon_tx) = connect_raw(&paths, || start_daemon(&paths), None).await?;
    daemon_tx
        .write_all(dial_line().as_bytes())
        .await
        .map_err(|e| JidrError::unexpected(format!("writing to the daemon: {e}")))?;

    let mut stdin = spawn_stdin();
    let mut stdin_open = true;
    let mut deadline: Option<tokio::time::Instant> = None;
    let mut buf = vec![0u8; 16 * 1024];
    loop {
        tokio::select! {
            read = daemon_rx.read(&mut buf) => match read {
                Ok(0) => return Ok(()),
                Ok(n) => {
                    // The SSH side is gone: nobody is left to answer.
                    let mut stdout = std::io::stdout().lock();
                    if stdout.write_all(&buf[..n]).and_then(|()| stdout.flush()).is_err() {
                        return Ok(());
                    }
                }
                Err(e) => return Err(JidrError::unexpected(format!("reading from the daemon: {e}"))),
            },
            chunk = stdin.recv(), if stdin_open => match chunk {
                Some(chunk) => {
                    if daemon_tx.write_all(&chunk).await.is_err() {
                        return Ok(());
                    }
                }
                None => {
                    stdin_open = false;
                    let _ = daemon_tx.shutdown().await;
                    deadline = Some(tokio::time::Instant::now() + CLOSE_WAIT);
                }
            },
            () = wait_until(deadline), if deadline.is_some() => return Ok(()),
        }
    }
}

async fn wait_until(deadline: Option<tokio::time::Instant>) {
    match deadline {
        Some(d) => tokio::time::sleep_until(d).await,
        None => std::future::pending().await,
    }
}

/// The `dial` notification with the SSH environment that is set.
fn dial_line() -> String {
    let mut params = Map::new();
    for (key, var) in [
        ("ssh_client", "SSH_CLIENT"),
        ("ssh_connection", "SSH_CONNECTION"),
    ] {
        if let Ok(v) = std::env::var(var) {
            params.insert(key.into(), Value::String(v));
        }
    }
    let mut line = json!({ "jsonrpc": "2.0", "method": DIAL_METHOD, "params": params }).to_string();
    line.push('\n');
    line
}

/// Reads stdin on a thread (the workspace's tokio has no `io-std`) and sends
/// its chunks; the channel closes at end of input.
fn spawn_stdin() -> mpsc::Receiver<Vec<u8>> {
    let (tx, rx) = mpsc::channel(8);
    std::thread::spawn(move || {
        let mut stdin = std::io::stdin().lock();
        let mut buf = vec![0u8; 16 * 1024];
        loop {
            match stdin.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if tx.blocking_send(buf[..n].to_vec()).is_err() {
                        break;
                    }
                }
            }
        }
    });
    rx
}

/// Whether `dial` runs from an `ssh` session, whose environment a client
/// may have set.
fn in_ssh_session() -> bool {
    std::env::var_os("SSH_CONNECTION").is_some() || std::env::var_os("SSH_CLIENT").is_some()
}

/// Starts the daemon: through launchd when this Mac has the server's service
/// installed, else detached, as the client does. In an `ssh` session the
/// daemon is this `jidr`, with no `JIDR_*` overrides (RF29).
fn start_daemon(paths: &JidrPaths) -> JidrResult<()> {
    let ssh = in_ssh_session();
    #[cfg(target_os = "macos")]
    if let Some(home) = launch_agent() {
        return kickstart(&home, ssh);
    }
    let opts = if ssh {
        let program = std::env::current_exe()
            .map_err(|e| JidrError::unexpected(format!("finding this jidr's path: {e}")))?;
        SpawnOptions {
            program: Some(program),
            ssh_session: true,
            ..SpawnOptions::default()
        }
    } else {
        SpawnOptions::default()
    };
    spawn_daemon(paths, &opts)
}

/// The home directory, when it holds the server's LaunchAgent plist.
#[cfg(target_os = "macos")]
fn launch_agent() -> Option<std::path::PathBuf> {
    let home = std::path::PathBuf::from(std::env::var_os("HOME")?);
    let plist = home
        .join("Library")
        .join("LaunchAgents")
        .join(format!("{LAUNCHD_LABEL}.plist"));
    plist.is_file().then_some(home)
}

/// `launchctl kickstart gui/<uid>/ly.jidr.daemon`, the uid being the home
/// directory's owner. `JIDR_LAUNCHCTL` names the program, except in an `ssh`
/// session (RF29).
#[cfg(target_os = "macos")]
fn kickstart(home: &std::path::Path, ssh: bool) -> JidrResult<()> {
    let uid = home_uid(home)?;
    let program = std::env::var_os(LAUNCHCTL_ENV)
        .filter(|_| !ssh)
        .unwrap_or_else(|| "launchctl".into());
    let target = format!("gui/{uid}/{LAUNCHD_LABEL}");
    let out = std::process::Command::new(&program)
        .args(["kickstart", &target])
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|e| {
            JidrError::unexpected(format!(
                "cannot run {} kickstart {target}: {e}",
                program.to_string_lossy()
            ))
        })?;
    if out.status.success() {
        Ok(())
    } else {
        Err(JidrError::unexpected(format!(
            "launchctl kickstart {target} failed: {} (log in to the Mac, or turn on automatic login, so the LaunchAgent is loaded)",
            String::from_utf8_lossy(&out.stderr).trim()
        )))
    }
}
