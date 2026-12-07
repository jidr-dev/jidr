//! `jidr server`: set up and check a computer that serves its devices to
//! remote hosts (D53). The report is built from commands the daemon already
//! has (`daemon.status`, `sdk.status`, `host.budget`, `simulator.runtimes`),
//! so it describes the daemon the client is connected to, here or on a
//! `--host`.

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use jidr_client::Client;
use jidr_core::{JidrError, JidrResult};
use serde::Serialize;
use serde_json::{Value, json};

use crate::output;

/// `jidr server status`: asks the daemon and puts the answers together.
pub async fn status(c: &Client) -> JidrResult<Value> {
    let daemon = c.call("daemon.status", json!({})).await?;
    let sdk = c.call("sdk.status", json!({})).await?;
    let budget = c.call("host.budget", json!({})).await?;
    // Xcode only matters on a Mac: simulators need its `simctl`.
    let xcode = if daemon["os"] == "macos" {
        Some(
            c.call("simulator.runtimes", json!({}))
                .await
                .map_err(|e| e.message),
        )
    } else {
        None
    };
    Ok(report(&daemon, &sdk, &budget, xcode))
}

/// Puts the daemon's answers into the report. `xcode` is `None` off macOS,
/// else the result of `simulator.runtimes` or its error message.
pub fn report(
    daemon: &Value,
    sdk: &Value,
    budget: &Value,
    xcode: Option<Result<Value, String>>,
) -> Value {
    let hypervisor = json!({
        "kind": match daemon["os"].as_str() {
            Some("macos") => "hvf",
            Some("windows") => "whpx",
            _ => "kvm",
        },
        "ready": sdk["hypervisor"].as_bool().unwrap_or(false),
        "problem": sdk["hypervisor_problem"],
    });
    let xcode = match xcode {
        None => Value::Null,
        Some(Ok(runtimes)) => json!({
            "ready": true,
            "problem": null,
            "runtimes": runtimes.as_array().map_or(0, Vec::len),
        }),
        Some(Err(message)) => json!({ "ready": false, "problem": message, "runtimes": 0 }),
    };
    let mut r = json!({
        "daemon": {
            "version": daemon["version"],
            "pid": daemon["pid"],
            "uptime_s": daemon["uptime_s"],
            "socket": daemon["socket"],
            "os": daemon["os"],
        },
        "server": daemon["server"].as_bool().unwrap_or(false),
        "hypervisor": hypervisor,
        "xcode": xcode,
        "sdk": {
            "tools_sdk": sdk["tools_sdk"],
            "emulator_version": sdk["emulator_version"],
            "installed_images": sdk["installed_images"],
        },
        "budget": budget,
        "remote_connections": daemon["remote_connections"],
        "transfers": daemon["transfers"],
        "gui_session": daemon["gui_session"],
    });
    r["warnings"] = json!(warnings(&r));
    r
}

fn warnings(r: &Value) -> Vec<String> {
    let mut w = Vec::new();
    if r["server"] != true {
        w.push(
            "The daemon isn't in server mode, so it exits when idle; run `jidr daemon --server`"
                .to_owned(),
        );
    }
    if r["hypervisor"]["ready"] != true {
        let kind = r["hypervisor"]["kind"].as_str().unwrap_or("kvm");
        let problem = r["hypervisor"]["problem"].as_str().unwrap_or("");
        w.push(
            format!("Hardware virtualization ({kind}) isn't usable. {problem}")
                .trim()
                .to_owned(),
        );
    }
    if r["xcode"]["ready"] == false {
        w.push(format!(
            "Xcode's simulator tools aren't usable: {}",
            r["xcode"]["problem"].as_str().unwrap_or("unknown error")
        ));
    }
    if r["sdk"]["tools_sdk"].is_null() {
        w.push("No Android SDK with an emulator: run `jidr sdk install`".to_owned());
    } else if r["sdk"]["installed_images"]
        .as_array()
        .is_none_or(Vec::is_empty)
    {
        w.push("No system image is installed: run `jidr image install`".to_owned());
    }
    if r["gui_session"] == false {
        w.push(
            "The daemon has no GUI session: emulators and simulators need a logged-in user on this Mac (log in, or turn on automatic login)"
                .to_owned(),
        );
    }
    let (bytes, max) = (
        r["transfers"]["bytes"].as_u64().unwrap_or(0),
        r["transfers"]["max_bytes"].as_u64().unwrap_or(0),
    );
    if max > 0 && bytes >= max {
        w.push(
            "The transfers folder is full: uploads are refused until files are deleted or `transfers_max_mb` is raised"
                .to_owned(),
        );
    }
    w
}

fn mb(bytes: &Value) -> String {
    format!("{} MB", bytes.as_u64().unwrap_or(0) / (1024 * 1024))
}

pub fn text(r: &Value) -> String {
    let yes_no = |b: bool| if b { "yes" } else { "no" };
    let mut lines = vec![
        format!(
            "Daemon: {} (pid {}, up {} s, {})",
            r["daemon"]["version"].as_str().unwrap_or("?"),
            r["daemon"]["pid"],
            r["daemon"]["uptime_s"],
            r["daemon"]["os"].as_str().unwrap_or("?"),
        ),
        format!("Server mode: {}", yes_no(r["server"] == true)),
    ];
    let h = &r["hypervisor"];
    lines.push(format!(
        "Hypervisor ({}): {}",
        h["kind"].as_str().unwrap_or("?"),
        if h["ready"] == true {
            "ready"
        } else {
            "not usable"
        }
    ));
    if !r["xcode"].is_null() {
        lines.push(format!(
            "Xcode: {}",
            if r["xcode"]["ready"] == true {
                format!("ready ({} simulator runtimes)", r["xcode"]["runtimes"])
            } else {
                "not usable".to_owned()
            }
        ));
    }
    lines.push(format!(
        "Android SDK: {}",
        match r["sdk"]["tools_sdk"].as_str() {
            Some(p) => match r["sdk"]["emulator_version"].as_str() {
                Some(v) => format!("{p} (emulator {v})"),
                None => p.to_owned(),
            },
            None => "not installed".to_owned(),
        }
    ));
    let images: Vec<&str> = r["sdk"]["installed_images"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    lines.push(if images.is_empty() {
        "Images: none installed".to_owned()
    } else {
        format!("Images: {}", images.join(", "))
    });
    lines.push(
        output::budget(&r["budget"])
            .lines()
            .next()
            .unwrap_or("")
            .to_owned(),
    );
    lines.push(format!("Remote connections: {}", r["remote_connections"]));
    lines.push(format!(
        "Transfers folder: {} of {}",
        mb(&r["transfers"]["bytes"]),
        mb(&r["transfers"]["max_bytes"])
    ));
    if let Some(g) = r["gui_session"].as_bool() {
        lines.push(format!("GUI session: {}", yes_no(g)));
    }
    for w in r["warnings"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
    {
        lines.push(format!("Warning: {w}"));
    }
    lines.join("\n")
}

// ---- `jidr server install` and `uninstall` (D53) ----------------------

/// The launchd service of a Mac server.
pub const LAUNCHD_LABEL: &str = "ly.jidr.daemon";
/// Names the `launchctl` program (tests point it at a fake).
pub const LAUNCHCTL_ENV: &str = "JIDR_LAUNCHCTL";
/// Overrides the operating system `install` and `uninstall` set up for
/// (`linux`, `macos`; anything else is refused). Tests use it to run both
/// flows on any machine.
pub const SERVER_OS_ENV: &str = "JIDR_SERVER_OS";
const SYSTEMCTL_ENV: &str = "JIDR_SYSTEMCTL";
const LOGINCTL_ENV: &str = "JIDR_LOGINCTL";
const FDESETUP_ENV: &str = "JIDR_FDESETUP";
const DEFAULTS_ENV: &str = "JIDR_DEFAULTS";
const ID_ENV: &str = "JIDR_ID";
const UNIT_NAME: &str = "jidr.service";

/// The service manager of the machine.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Platform {
    Linux,
    Macos,
}

impl Platform {
    /// The platform for `os` (`std::env::consts::OS`, or `JIDR_SERVER_OS`).
    pub fn parse(os: &str) -> JidrResult<Self> {
        match os {
            "linux" => Ok(Self::Linux),
            "macos" => Ok(Self::Macos),
            other => Err(JidrError::usage(format!(
                "servers are Linux and macOS: `jidr server install` and `uninstall` don't support {other}"
            ))),
        }
    }

    /// This machine's platform, or the one `JIDR_SERVER_OS` names.
    pub fn current() -> JidrResult<Self> {
        match std::env::var(SERVER_OS_ENV) {
            Ok(os) if !os.is_empty() => Self::parse(&os),
            _ => Self::parse(std::env::consts::OS),
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Linux => "linux",
            Self::Macos => "macos",
        }
    }
}

/// The programs `install` and `uninstall` run, each overridable by an
/// environment variable (tests point them at fakes).
#[derive(Debug, Clone)]
pub struct Tools {
    pub systemctl: OsString,
    pub loginctl: OsString,
    pub launchctl: OsString,
    /// `fdesetup status`: is FileVault on?
    pub fdesetup: OsString,
    /// `defaults read … autoLoginUser`: is automatic login on?
    pub defaults: OsString,
    /// `id -nG`: the user's groups.
    pub id: OsString,
}

impl Tools {
    pub fn from_env() -> Self {
        let tool = |var: &str, default: &str| {
            std::env::var_os(var)
                .filter(|v| !v.is_empty())
                .unwrap_or_else(|| default.into())
        };
        Self {
            systemctl: tool(SYSTEMCTL_ENV, "systemctl"),
            loginctl: tool(LOGINCTL_ENV, "loginctl"),
            launchctl: tool(LAUNCHCTL_ENV, "launchctl"),
            fdesetup: tool(FDESETUP_ENV, "fdesetup"),
            defaults: tool(DEFAULTS_ENV, "defaults"),
            id: tool(ID_ENV, "id"),
        }
    }
}

/// What `install` or `uninstall` did.
#[derive(Debug, Clone, Serialize)]
pub struct SetupReport {
    pub platform: &'static str,
    /// The unit file or the plist.
    pub file: PathBuf,
    /// `installed`, `updated`, `unchanged`, `removed` or `not_installed`.
    pub action: &'static str,
    pub warnings: Vec<String>,
}

/// The systemd user unit that runs `exe daemon --server`.
pub fn render_unit(exe: &Path) -> String {
    format!(
        "[Unit]\n\
         Description=Jidr daemon (server mode)\n\
         After=network.target\n\
         \n\
         [Service]\n\
         Type=simple\n\
         ExecStart={} daemon --server\n\
         Restart=on-failure\n\
         RestartSec=5\n\
         \n\
         [Install]\n\
         WantedBy=default.target\n",
        systemd_word(&exe.to_string_lossy())
    )
}

/// Quotes `s` for an `ExecStart=` line when it needs it.
fn systemd_word(s: &str) -> String {
    if s.chars()
        .any(|c| c.is_whitespace() || "\"'\\%$".contains(c))
    {
        let escaped = s
            .replace('\\', "\\\\")
            .replace('"', "\\\"")
            .replace('%', "%%")
            .replace('$', "$$");
        format!("\"{escaped}\"")
    } else {
        s.to_owned()
    }
}

/// The LaunchAgent plist that runs `exe daemon --server` in the user's GUI
/// session and keeps it running.
pub fn render_plist(exe: &Path) -> String {
    let exe = exe
        .to_string_lossy()
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;");
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
         <plist version=\"1.0\">\n\
         <dict>\n\
         \x20 <key>Label</key>\n\
         \x20 <string>{LAUNCHD_LABEL}</string>\n\
         \x20 <key>ProgramArguments</key>\n\
         \x20 <array>\n\
         \x20   <string>{exe}</string>\n\
         \x20   <string>daemon</string>\n\
         \x20   <string>--server</string>\n\
         \x20 </array>\n\
         \x20 <key>RunAtLoad</key>\n\
         \x20 <true/>\n\
         \x20 <key>KeepAlive</key>\n\
         \x20 <true/>\n\
         </dict>\n\
         </plist>\n"
    )
}

/// Where the service file lives under `home`.
pub fn service_file(platform: Platform, home: &Path) -> PathBuf {
    match platform {
        Platform::Linux => home
            .join(".config")
            .join("systemd")
            .join("user")
            .join(UNIT_NAME),
        Platform::Macos => home
            .join("Library")
            .join("LaunchAgents")
            .join(format!("{LAUNCHD_LABEL}.plist")),
    }
}

/// The uid of the owner of `home`, which is the user whose `gui/<uid>`
/// launchd domain holds the agent (as `daemon dial` does).
#[cfg(unix)]
pub fn home_uid(home: &Path) -> JidrResult<u32> {
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata(home)
        .map(|m| m.uid())
        .map_err(|e| JidrError::unexpected(format!("reading {}: {e}", home.display())))
}

#[cfg(not(unix))]
pub fn home_uid(_home: &Path) -> JidrResult<u32> {
    Err(JidrError::usage("servers are Linux and macOS"))
}

/// Runs a service tool; a failure carries its stderr and `hint`.
fn run_tool(program: &OsStr, args: &[&str], hint: &str) -> JidrResult<()> {
    let shown = format!("{} {}", program.to_string_lossy(), args.join(" "));
    let out = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| JidrError::unexpected(format!("cannot run {shown}: {e}")))?;
    if out.status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&out.stderr);
    Err(JidrError::unexpected(format!(
        "{shown} failed: {}{hint}",
        stderr.trim()
    )))
}

/// The stdout of a probe program, `None` when it can't run or fails.
fn probe(program: &OsStr, args: &[&str]) -> Option<String> {
    let out = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

/// Installs the service for `exe` under `home` and starts it. A second call
/// with the same `exe` changes nothing.
pub fn install(
    platform: Platform,
    home: &Path,
    exe: &Path,
    tools: &Tools,
) -> JidrResult<SetupReport> {
    let file = service_file(platform, home);
    let content = match platform {
        Platform::Linux => render_unit(exe),
        Platform::Macos => render_plist(exe),
    };
    let existing = std::fs::read_to_string(&file).ok();
    let warnings = install_warnings(platform, exe, tools);
    if existing.as_deref() == Some(content.as_str()) {
        return Ok(SetupReport {
            platform: platform.name(),
            file,
            action: "unchanged",
            warnings,
        });
    }
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir)
            .map_err(|e| JidrError::unexpected(format!("creating {}: {e}", dir.display())))?;
    }
    std::fs::write(&file, &content)
        .map_err(|e| JidrError::unexpected(format!("writing {}: {e}", file.display())))?;
    if let Err(e) = start(platform, home, &file, existing.is_some(), tools) {
        // Otherwise a second `install` would take the file for a finished one.
        if existing.is_none() {
            let _ = std::fs::remove_file(&file);
        }
        return Err(e);
    }
    Ok(SetupReport {
        platform: platform.name(),
        file,
        action: if existing.is_some() {
            "updated"
        } else {
            "installed"
        },
        warnings,
    })
}

/// Loads and starts the service whose file was just written.
fn start(
    platform: Platform,
    home: &Path,
    file: &Path,
    replacing: bool,
    tools: &Tools,
) -> JidrResult<()> {
    match platform {
        Platform::Linux => {
            let hint = " (`systemctl --user` needs a login session of this user: log in over ssh or at the console and try again)";
            run_tool(&tools.systemctl, &["--user", "daemon-reload"], hint)?;
            run_tool(
                &tools.systemctl,
                &["--user", "enable", "--now", UNIT_NAME],
                hint,
            )?;
            if replacing {
                run_tool(&tools.systemctl, &["--user", "restart", UNIT_NAME], hint)?;
            }
            run_tool(&tools.loginctl, &["enable-linger"], "")
        }
        Platform::Macos => {
            let domain = format!("gui/{}", home_uid(home)?);
            if replacing {
                // Unloads the old definition; it may not be loaded at all.
                let _ = run_tool(
                    &tools.launchctl,
                    &["bootout", &format!("{domain}/{LAUNCHD_LABEL}")],
                    "",
                );
            }
            run_tool(
                &tools.launchctl,
                &["bootstrap", &domain, &file.to_string_lossy()],
                " (the agent loads into the user's GUI session: log in to the Mac, or turn on automatic login, then run `jidr server install` again)",
            )
        }
    }
}

/// Stops the service and removes its file. Nothing installed is a no-op.
/// Linux keeps lingering on (other services of the user may rely on it).
pub fn uninstall(platform: Platform, home: &Path, tools: &Tools) -> JidrResult<SetupReport> {
    let file = service_file(platform, home);
    let mut report = SetupReport {
        platform: platform.name(),
        file: file.clone(),
        action: "not_installed",
        warnings: Vec::new(),
    };
    if !file.is_file() {
        return Ok(report);
    }
    match platform {
        Platform::Linux => {
            // Not enabled or not running is fine; the file goes either way.
            let _ = run_tool(
                &tools.systemctl,
                &["--user", "disable", "--now", UNIT_NAME],
                "",
            );
            remove(&file)?;
            let _ = run_tool(&tools.systemctl, &["--user", "daemon-reload"], "");
            report.warnings.push(
                "Lingering is still on for this user; turn it off with `loginctl disable-linger` if nothing else needs it"
                    .to_owned(),
            );
        }
        Platform::Macos => {
            let target = format!("gui/{}/{LAUNCHD_LABEL}", home_uid(home)?);
            let _ = run_tool(&tools.launchctl, &["bootout", &target], "");
            remove(&file)?;
        }
    }
    report.action = "removed";
    Ok(report)
}

fn remove(file: &Path) -> JidrResult<()> {
    std::fs::remove_file(file)
        .map_err(|e| JidrError::unexpected(format!("removing {}: {e}", file.display())))
}

/// What would stop the service from working unattended, from probes that
/// are skipped when they can't run.
fn install_warnings(platform: Platform, exe: &Path, tools: &Tools) -> Vec<String> {
    let mut w = Vec::new();
    w.extend(ssh_path_warning(platform, exe));
    match platform {
        Platform::Linux => {
            if let Some(groups) = probe(&tools.id, &["-nG"])
                && !groups.split_whitespace().any(|g| g == "kvm")
            {
                w.push("This user isn't in the kvm group, so emulators can't use KVM: run `sudo usermod -aG kvm $USER`, then log out and back in".to_owned());
            }
        }
        Platform::Macos => {
            if probe(&tools.fdesetup, &["status"]).is_some_and(|s| s.contains("FileVault is On")) {
                w.push("FileVault is on: after a restart the Mac waits for a password at the console before anything (ssh, the agent) starts. Turn FileVault off for an unattended server".to_owned());
            }
            let auto_login = probe(
                &tools.defaults,
                &[
                    "read",
                    "/Library/Preferences/com.apple.loginwindow",
                    "autoLoginUser",
                ],
            );
            if auto_login.is_none_or(|u| u.is_empty()) {
                w.push("Automatic login is off: after a restart the agent doesn't load until someone logs in at the Mac (System Settings > Users & Groups > Automatic login)".to_owned());
            }
        }
    }
    w
}

/// The `PATH` a non-interactive `ssh host command` gets by default. macOS is
/// what gate 0a (2026-12-07) saw on an M1 Mac. Linux is the usual
/// Debian/Ubuntu default as documented: gate 0a only checked that
/// `/usr/local/bin` is on it, not the rest.
fn default_ssh_path(platform: Platform) -> &'static [&'static str] {
    match platform {
        Platform::Macos => &["/usr/bin", "/bin", "/usr/sbin", "/sbin"],
        Platform::Linux => &[
            "/usr/local/sbin",
            "/usr/local/bin",
            "/usr/sbin",
            "/usr/bin",
            "/sbin",
            "/bin",
        ],
    }
}

/// A warning when the folder of `exe` isn't on the default non-interactive
/// `ssh` `PATH`: `ssh host jidr daemon dial` (and so `remote add`) then
/// reports `no_jidr`, though the service itself runs fine.
pub fn ssh_path_warning(platform: Platform, exe: &Path) -> Option<String> {
    let dir = exe.parent()?;
    if default_ssh_path(platform)
        .iter()
        .any(|p| Path::new(p) == dir)
    {
        return None;
    }
    let (dir, exe) = (dir.display(), exe.display());
    let fix = match platform {
        Platform::Macos => format!("add `export PATH=\"{dir}:$PATH\"` to ~/.zshenv"),
        Platform::Linux => format!(
            "add `export PATH=\"{dir}:$PATH\"` to ~/.bashrc, above its early return for non-interactive shells"
        ),
    };
    Some(format!(
        "{dir} isn't on the PATH of a non-interactive ssh session, so `ssh <host> jidr daemon dial` won't find jidr: {fix}, or use the absolute path in the key's forced command: command=\"{exe} daemon dial\",restrict"
    ))
}

pub fn setup_text(r: &SetupReport) -> String {
    let mut lines = vec![match r.action {
        "installed" => format!(
            "Installed and started the Jidr server: {}",
            r.file.display()
        ),
        "updated" => format!(
            "Updated the Jidr server to this jidr and restarted it: {}",
            r.file.display()
        ),
        "unchanged" => format!(
            "The Jidr server is already installed for this jidr: {} (nothing changed)",
            r.file.display()
        ),
        "removed" => format!("Stopped and removed the Jidr server: {}", r.file.display()),
        _ => format!(
            "The Jidr server isn't installed ({} doesn't exist)",
            r.file.display()
        ),
    }];
    lines.extend(r.warnings.iter().map(|w| format!("Warning: {w}")));
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn daemon(os: &str, server: bool, gui: Value) -> Value {
        json!({
            "version": "1.0.0", "pid": 7, "uptime_s": 3, "socket": "/s", "os": os,
            "server": server, "remote_connections": 2,
            "transfers": { "bytes": 3 * 1024 * 1024, "max_bytes": 8192u64 * 1024 * 1024 },
            "gui_session": gui,
        })
    }

    fn sdk(ready: bool) -> Value {
        json!({
            "tools_sdk": "/sdk", "emulator_version": "35.1",
            "hypervisor": ready,
            "hypervisor_problem": if ready { Value::Null } else { json!("add yourself to the kvm group") },
            "installed_images": ["system-images;android-35;google_apis;arm64-v8a"],
        })
    }

    #[test]
    fn a_healthy_linux_server_has_no_warnings() {
        let budget = json!({ "used_mb": 0, "budget_mb": 1024, "budget_percent": 75, "total_mb": 2048, "available_mb": 1024 });
        let r = report(
            &daemon("linux", true, Value::Null),
            &sdk(true),
            &budget,
            None,
        );
        assert_eq!(r["warnings"], json!([]), "{r}");
        assert_eq!(r["hypervisor"]["kind"], "kvm");
        assert!(r["xcode"].is_null());
        let t = text(&r);
        assert!(t.contains("Server mode: yes"), "{t}");
        assert!(t.contains("Remote connections: 2"), "{t}");
        assert!(t.contains("Transfers folder: 3 MB of 8192 MB"), "{t}");
        assert!(!t.contains("GUI session"), "{t}");
    }

    #[test]
    fn warns_when_jidr_is_off_the_default_ssh_path() {
        let w = ssh_path_warning(Platform::Macos, Path::new("/opt/homebrew/bin/jidr")).unwrap();
        assert!(w.contains("~/.zshenv"), "{w}");
        assert!(
            w.contains("command=\"/opt/homebrew/bin/jidr daemon dial\",restrict"),
            "{w}"
        );
        let w = ssh_path_warning(Platform::Linux, Path::new("/home/u/.cargo/bin/jidr")).unwrap();
        assert!(w.contains("~/.bashrc"), "{w}");
    }

    #[test]
    fn no_ssh_path_warning_in_the_default_path() {
        assert!(ssh_path_warning(Platform::Macos, Path::new("/usr/bin/jidr")).is_none());
        assert!(ssh_path_warning(Platform::Linux, Path::new("/usr/local/bin/jidr")).is_none());
        // /usr/local/bin is not on a Mac's default ssh PATH.
        assert!(ssh_path_warning(Platform::Macos, Path::new("/usr/local/bin/jidr")).is_some());
    }

    #[test]
    fn warns_about_a_plain_daemon_a_missing_gui_session_and_a_broken_hypervisor() {
        let r = report(
            &daemon("macos", false, json!(false)),
            &sdk(false),
            &json!({}),
            Some(Err("no simctl".into())),
        );
        let w = r["warnings"].to_string();
        for needle in ["server mode", "hvf", "Xcode", "GUI session"] {
            assert!(w.contains(needle), "{needle} in {w}");
        }
        assert!(text(&r).contains("Warning: The daemon has no GUI session"));
    }
}
