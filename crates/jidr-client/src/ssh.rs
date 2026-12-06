//! The SSH transport (D53): `ssh <target> jidr daemon dial`, whose stdin and
//! stdout carry the protocol, and what `ssh`'s exit status and stderr mean.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use jidr_core::{ErrorCode, JidrError, JidrPaths, JidrResult};
use serde_json::json;
use sha2::{Digest, Sha256};
use tokio::io::AsyncReadExt;
use tokio::process::{Child, Command};
use tokio::task::JoinHandle;

use crate::hosts::SshTarget;
use crate::transport::{Reader, Writer};

/// Names the program that stands for `ssh` (tests point it at a fake).
pub const SSH_ENV: &str = "JIDR_SSH";
/// What the server runs.
const REMOTE_COMMAND: &str = "jidr daemon dial";
/// How long `ControlPersist` keeps the master connection after the last client.
const CONTROL_PERSIST_S: u32 = 60;
/// The longest control socket path we allow: macOS's `sun_path` is 104 bytes
/// (Linux 108), minus the NUL, minus the 17 bytes (`.` and 16 random
/// characters) `ssh` appends to the name while it binds the socket.
const MAX_CONTROL_PATH: usize = 104 - 1 - 17;
/// `%C` expands to the SHA-1 of the connection, in hex.
const CONTROL_NAME_LEN: usize = 40;
/// How long to wait for `ssh` to exit after the connection broke.
const EXIT_WAIT: Duration = Duration::from_secs(2);
/// The reconnect backoff of a broken connection: 1, 2, 4 ... up to 30 s.
const RECONNECT_START: Duration = Duration::from_secs(1);
const RECONNECT_MAX: Duration = Duration::from_secs(30);
/// How much of `ssh`'s stderr is kept.
const STDERR_CAP: usize = 8 * 1024;

/// How to run `ssh`.
#[derive(Debug, Clone, Default)]
pub struct SshOptions {
    /// The `ssh` program. Default: `$JIDR_SSH`, then `ssh` on `PATH`.
    pub program: Option<PathBuf>,
    /// The wait before the first reconnect (default 1 s); it doubles after
    /// each failed attempt up to `reconnect_max`.
    pub reconnect_start: Option<Duration>,
    /// The longest wait between reconnect attempts (default 30 s).
    pub reconnect_max: Option<Duration>,
}

impl SshOptions {
    /// The reconnect backoff: first wait and cap.
    pub(crate) fn backoff(&self) -> (Duration, Duration) {
        (
            self.reconnect_start.unwrap_or(RECONNECT_START),
            self.reconnect_max.unwrap_or(RECONNECT_MAX),
        )
    }

    fn program(&self) -> OsString {
        self.program
            .as_ref()
            .map(|p| p.clone().into_os_string())
            .or_else(|| std::env::var_os(SSH_ENV))
            .unwrap_or_else(|| "ssh".into())
    }
}

/// The folder for `ssh`'s control sockets: `<data>/ssh`, or
/// `/tmp/jidr-<8 hex of the SHA-256 of the data folder>` when
/// `<folder>/<%C>` would pass the socket path limit. A pure function; the
/// folder is created by [`ensure_control_dir`].
pub fn control_dir(paths: &JidrPaths) -> PathBuf {
    let dir = paths.data.join("ssh");
    let longest = dir.as_os_str().len() + 1 + CONTROL_NAME_LEN;
    if longest <= MAX_CONTROL_PATH {
        return dir;
    }
    let digest = Sha256::digest(paths.data.as_os_str().as_encoded_bytes());
    PathBuf::from("/tmp").join(format!("jidr-{}", &hex::encode(digest)[..8]))
}

/// Creates the control folder (mode `0700`) and returns it.
fn ensure_control_dir(paths: &JidrPaths) -> JidrResult<PathBuf> {
    let dir = control_dir(paths);
    let fail = |e: std::io::Error| {
        JidrError::unexpected(format!(
            "cannot create the ssh control folder {}: {e}",
            dir.display()
        ))
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&dir)
            .map_err(fail)?;
        // A folder that already existed may have looser rights.
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).map_err(fail)?;
    }
    #[cfg(not(unix))]
    std::fs::create_dir_all(&dir).map_err(fail)?;
    Ok(dir)
}

/// The arguments of `ssh` for `target`. `control` is the control socket
/// folder; without it (Windows, D10) no `Control*` option is given.
pub fn ssh_args(target: &SshTarget, control: Option<&Path>) -> Vec<OsString> {
    let mut args: Vec<OsString> = vec!["-o".into(), "BatchMode=yes".into()];
    if let Some(dir) = control {
        let mut path = OsString::from("ControlPath=");
        path.push(dir.join("%C"));
        for opt in [
            OsString::from("ControlMaster=auto"),
            path,
            OsString::from(format!("ControlPersist={CONTROL_PERSIST_S}")),
        ] {
            args.push("-o".into());
            args.push(opt);
        }
    }
    if let Some(port) = target.port {
        args.push("-p".into());
        args.push(port.to_string().into());
    }
    args.push(target.destination().into());
    args.push(REMOTE_COMMAND.into());
    args
}

/// A running `ssh`: its streams go to the handshake, the rest stays here.
pub(crate) struct Ssh {
    child: Child,
    stderr: JoinHandle<String>,
    host: String,
    destination: String,
    port: Option<u16>,
}

impl Ssh {
    /// Starts `ssh` for the host `name`. The child is killed when this drops.
    pub(crate) fn spawn(
        paths: &JidrPaths,
        name: &str,
        target: &SshTarget,
        opts: &SshOptions,
    ) -> JidrResult<(Self, Reader, Writer)> {
        // Windows' OpenSSH isn't known to support ControlMaster (D10).
        let control = if cfg!(windows) {
            None
        } else {
            Some(ensure_control_dir(paths)?)
        };
        let program = opts.program();
        let mut child = Command::new(&program)
            .args(ssh_args(target, control.as_deref()))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| {
                JidrError::unexpected(format!(
                    "cannot run ssh ({}): {e}",
                    Path::new(&program).display()
                ))
            })?;
        let (Some(stdin), Some(stdout), Some(mut stderr)) =
            (child.stdin.take(), child.stdout.take(), child.stderr.take())
        else {
            return Err(JidrError::unexpected("ssh started without its pipes"));
        };
        let stderr = tokio::spawn(async move {
            let mut kept = Vec::new();
            let mut buf = [0u8; 1024];
            while let Ok(n) = stderr.read(&mut buf).await {
                if n == 0 {
                    break;
                }
                // Keep reading after the cap so `ssh` never blocks on a full pipe.
                let room = STDERR_CAP.saturating_sub(kept.len());
                kept.extend_from_slice(&buf[..n.min(room)]);
            }
            String::from_utf8_lossy(&kept).into_owned()
        });
        let ssh = Self {
            child,
            stderr,
            host: name.to_owned(),
            destination: target.destination(),
            port: target.port,
        };
        Ok((ssh, Box::new(stdout), Box::new(stdin)))
    }

    /// Turns a failed handshake into what `ssh` said, when `ssh` has ended
    /// with an error; any other error is returned as it is.
    pub(crate) async fn explain(mut self, error: JidrError) -> JidrError {
        let Ok(Ok(status)) = tokio::time::timeout(EXIT_WAIT, self.child.wait()).await else {
            return error;
        };
        if status.success() {
            return error;
        }
        let stderr = tokio::time::timeout(EXIT_WAIT, &mut self.stderr)
            .await
            .ok()
            .and_then(Result::ok)
            .unwrap_or_default();
        let ctx = Failure {
            host: &self.host,
            destination: &self.destination,
            port: self.port,
        };
        classify(&ctx, status.code(), &stderr)
    }
}

/// Who `ssh` was talking to, for the messages.
struct Failure<'a> {
    host: &'a str,
    destination: &'a str,
    port: Option<u16>,
}

/// The typed error for an `ssh` that exited with `exit` and said `stderr`:
/// `unexpected` with `details.ssh` of `host_key`, `auth`, `no_jidr` or
/// `unreachable`; anything else is `unexpected` with what `ssh` said.
fn classify(f: &Failure<'_>, exit: Option<i32>, stderr: &str) -> JidrError {
    let said = stderr.trim();
    let has = |needles: &[&str]| needles.iter().any(|n| said.contains(n));
    let ssh_cmd = match f.port {
        Some(p) => format!("ssh -p {p} {}", f.destination),
        None => format!("ssh {}", f.destination),
    };
    let (kind, message) = if has(&[
        "Host key verification failed",
        "REMOTE HOST IDENTIFICATION HAS CHANGED",
    ]) {
        (
            "host_key",
            format!(
                "ssh does not trust the host key of '{}'; run `{ssh_cmd}` once in a terminal to check and accept it",
                f.host
            ),
        )
    } else if has(&["Permission denied", "Too many authentication failures"]) {
        (
            "auth",
            format!(
                "'{}' refused the ssh key for {}; load a key it accepts (ssh-add) or add yours to the server's authorized_keys",
                f.host, f.destination
            ),
        )
    } else if has(&[
        "jidr: command not found",
        "jidr: not found",
        "command not found: jidr",
        "jidr: No such file or directory",
    ]) || exit == Some(127)
    {
        (
            "no_jidr",
            format!(
                "jidr is not installed on '{}', or is not on the PATH of a non-interactive ssh session; install it (https://jidr.ly) and try again",
                f.host
            ),
        )
    } else if has(&[
        "Could not resolve hostname",
        "Connection refused",
        "Connection timed out",
        "Operation timed out",
        "No route to host",
        "Network is unreachable",
        "Connection reset by",
        "Connection closed by",
    ]) {
        (
            "unreachable",
            format!("cannot reach '{}' over ssh: {said}", f.host),
        )
    } else {
        let exit = exit.map_or_else(|| "a signal".to_owned(), |c| format!("status {c}"));
        let detail = if said.is_empty() {
            String::new()
        } else {
            format!(": {said}")
        };
        return JidrError::unexpected(format!("ssh to '{}' ended with {exit}{detail}", f.host));
    };
    JidrError::new(ErrorCode::Unexpected, message).with_data(json!({ "ssh": kind, "host": f.host }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paths(data: &str) -> JidrPaths {
        JidrPaths {
            data: PathBuf::from(data),
            cache: PathBuf::from("/c"),
            logs: PathBuf::from("/l"),
        }
    }

    #[test]
    fn a_short_data_folder_keeps_the_control_sockets_inside_it() {
        assert_eq!(control_dir(&paths("/d")), PathBuf::from("/d/ssh"));
    }

    #[test]
    fn a_long_data_folder_falls_back_to_tmp_with_a_hash() {
        let long = format!("/Users/{}/Library/Application Support/Jidr", "a".repeat(40));
        let dir = control_dir(&paths(&long));
        let name = dir.file_name().unwrap().to_str().unwrap();
        assert_eq!(dir.parent().unwrap(), Path::new("/tmp"));
        assert!(
            name.starts_with("jidr-") && name.len() == "jidr-".len() + 8,
            "{name}"
        );
        assert!(name[5..].chars().all(|c| c.is_ascii_hexdigit()));
        assert_eq!(dir, control_dir(&paths(&long)), "stable per data folder");
        assert!(dir.as_os_str().len() + 1 + CONTROL_NAME_LEN <= MAX_CONTROL_PATH);
    }

    #[test]
    fn the_arguments_carry_the_control_options_the_port_and_the_command() {
        let target = SshTarget::parse("ssh://me@mini:2222").unwrap();
        let args: Vec<String> = ssh_args(&target, Some(Path::new("/d/ssh")))
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            args,
            [
                "-o",
                "BatchMode=yes",
                "-o",
                "ControlMaster=auto",
                "-o",
                "ControlPath=/d/ssh/%C",
                "-o",
                "ControlPersist=60",
                "-p",
                "2222",
                "me@mini",
                "jidr daemon dial"
            ]
        );
        let bare = SshTarget::parse("ssh://mini").unwrap();
        let args = ssh_args(&bare, None);
        assert_eq!(args.len(), 4, "no Control options and no -p: {args:?}");
    }
}
