//! Remote hosts (D53): `jidr remote …`, and the one place that decides which
//! host a command runs on (`--host`, `JIDR_HOST`, or `host/device`).

use jidr_client::Client;
use jidr_client::hosts::Hosts;
use jidr_client::resolve::Resolved;
use jidr_core::{ErrorCode, JidrError, JidrPaths, JidrResult};
use serde_json::{Value, json};

use std::collections::HashMap;
use std::time::Duration;

use tokio::task::JoinSet;

use crate::cli::{Cmd, DaemonCmd, DeviceCmd, RemoteCmd, ServerCmd};
use crate::output::{self, Out};

/// How long one host gets to answer `device list --all-hosts`.
const ALL_HOSTS_TIMEOUT: Duration = Duration::from_secs(30);

/// The host `cmd` runs on (`None`: this machine), with the `host/` prefix
/// taken off every device argument so the command is sent as the server knows
/// it. `flag` is `--host` / `JIDR_HOST`. Only the device arguments the `Cmd`
/// names (and `params.device` of `jidr call`) are looked at, never argv.
pub fn route(cmd: &mut Cmd, flag: Option<&str>, paths: &JidrPaths) -> JidrResult<Option<String>> {
    route_with(cmd, flag, || Hosts::load(paths))
}

fn route_with(
    cmd: &mut Cmd,
    flag: Option<&str>,
    load: impl FnOnce() -> JidrResult<Hosts>,
) -> JidrResult<Option<String>> {
    let host = route_named(cmd, flag, load)?;
    match (&host, cmd_device(cmd)) {
        (None, Some(device)) => Err(JidrError::usage(format!(
            "{device} is on this computer; use adb directly"
        ))),
        _ => Ok(host),
    }
}

fn route_named(
    cmd: &mut Cmd,
    flag: Option<&str>,
    load: impl FnOnce() -> JidrResult<Hosts>,
) -> JidrResult<Option<String>> {
    // The saved hosts are managed on this machine, whatever `--host` says.
    if matches!(cmd, Cmd::Remote { cmd } if !matches!(cmd, RemoteCmd::Adb { .. })) {
        return Ok(None);
    }
    // It asks every host itself, so it can't also be sent to one.
    if let Cmd::Device {
        cmd: DeviceCmd::List { all_hosts: true },
    } = cmd
    {
        return match flag {
            Some(h) => Err(JidrError::usage(format!(
                "--all-hosts lists every host and can't run with --host {h} (or JIDR_HOST)"
            ))),
            None => Ok(None),
        };
    }
    local_only(cmd, flag)?;
    let mut call = call_params(cmd);
    let may_name_a_host = |s: &str| s.contains('/') || s.contains(':');
    let named = cmd.device_mut().is_some_and(|d| may_name_a_host(d))
        || cmd.device_names_mut().iter().any(|n| may_name_a_host(n))
        || call.as_ref().is_some_and(|(_, d)| may_name_a_host(d));
    if flag.is_none() && !named {
        return Ok(None);
    }
    // A broken hosts.json only matters once a host is in play.
    let hosts = load()?;

    let mut found: Vec<Option<String>> = Vec::new();
    if let Some(d) = cmd.device_mut() {
        found.push(split(&hosts, d)?);
    }
    for n in cmd.device_names_mut() {
        found.push(split(&hosts, n)?);
    }
    if let Some((_, d)) = &mut call {
        found.push(split(&hosts, d)?);
    }
    put_call_params(cmd, call);

    let mut named_hosts: Vec<&String> = found.iter().flatten().collect();
    named_hosts.dedup();
    if named_hosts.len() > 1 {
        return Err(JidrError::usage(
            "the devices are on different hosts; run one command per host",
        ));
    }
    let on_host = named_hosts.first().map(|h| (*h).clone());
    // With `--host` the plain names are that host's too.
    if flag.is_none() && on_host.is_some() && found.iter().any(Option::is_none) {
        return Err(JidrError::usage(
            "the devices mix a host's and this machine's; run one command for each",
        ));
    }
    let host = match (on_host, flag) {
        (Some(h), Some(f)) if h != f => {
            return Err(JidrError::usage(format!(
                "--host {f} conflicts with {h}/…; use one or the other"
            )));
        }
        (Some(h), _) => Some(h),
        (None, f) => f.map(str::to_owned),
    };
    if let Some(h) = &host
        && hosts.get(h).is_none()
    {
        return Err(JidrError::not_found(format!(
            "no host named '{h}' (`jidr remote ls` shows them, `jidr remote add` saves one)"
        )));
    }
    Ok(host)
}

/// The device `jidr remote adb` names.
fn cmd_device(cmd: &Cmd) -> Option<&str> {
    match cmd {
        Cmd::Remote {
            cmd: RemoteCmd::Adb { device, .. },
        } => Some(device),
        _ => None,
    }
}

/// Takes `host/` off `name`; returns the host it named.
fn split(hosts: &Hosts, name: &mut String) -> JidrResult<Option<String>> {
    let found = match hosts.resolve(name)? {
        Resolved::Local(_) => None,
        Resolved::Remote { host, device } => Some((host.name.clone(), device.to_owned())),
    };
    Ok(found.map(|(host, device)| {
        *name = device;
        host
    }))
}

/// `jidr call`'s parsed params and the `device` among them, when it is a string.
fn call_params(cmd: &Cmd) -> Option<(Value, String)> {
    let Cmd::Call {
        params: Some(p), ..
    } = cmd
    else {
        return None;
    };
    let v: Value = serde_json::from_str(p).ok()?;
    let device = v.get("device")?.as_str()?.to_owned();
    Some((v, device))
}

fn put_call_params(cmd: &mut Cmd, params: Option<(Value, String)>) {
    if let (Cmd::Call { params: p, .. }, Some((mut v, device))) = (cmd, params) {
        v["device"] = json!(device);
        *p = Some(v.to_string());
    }
}

/// `doctor`, `uninstall` and `daemon run|stop` act on this machine only: with
/// a host they would silently do that, so they are refused. `daemon dial`
/// is left out: it runs on the server, where a `JIDR_HOST` that an `ssh`
/// session passed on must not stop it.
pub fn local_only(cmd: &Cmd, host: Option<&str>) -> JidrResult<()> {
    let name = match cmd {
        Cmd::Doctor => "doctor",
        Cmd::Uninstall { .. } => "uninstall",
        Cmd::Server {
            cmd: ServerCmd::Install,
        } => "server install",
        Cmd::Server {
            cmd: ServerCmd::Uninstall,
        } => "server uninstall",
        Cmd::Daemon {
            action: None | Some(DaemonCmd::Run),
            ..
        } => "daemon run",
        Cmd::Daemon {
            action: Some(DaemonCmd::Stop),
            ..
        } => "daemon stop",
        _ => return Ok(()),
    };
    match host {
        Some(h) => Err(JidrError::usage(format!(
            "`jidr {name}` works on this machine only and can't run with --host {h} (or JIDR_HOST)"
        ))),
        None => Ok(()),
    }
}

/// Opens the connection to a saved host. A protocol mismatch is never
/// "restarted": the daemon to blame is on one machine or the other.
pub async fn connect(paths: &JidrPaths, host: &str) -> JidrResult<Client> {
    Client::connect_host(paths, host, "cli")
        .await
        .map_err(|e| stale_message(e, host))
}

/// Whether `e` is a `daemon_stale` about a remote host.
pub fn is_remote_stale(e: &JidrError) -> bool {
    e.code == ErrorCode::DaemonStale && e.data.as_ref().is_some_and(|d| d["remote"] == true)
}

fn stale_message(mut e: JidrError, host: &str) -> JidrError {
    if is_remote_stale(&e) {
        e.message = format!(
            "{}\nhost '{host}' and this machine run different releases of jidr: upgrade jidr on the older side (`jidr --version` here, `ssh {host} jidr --version` there); --restart-stale does not apply to remote hosts",
            e.message
        );
    }
    e
}

pub async fn run(paths: &JidrPaths, cmd: &RemoteCmd, out: Out) -> JidrResult<()> {
    match cmd {
        RemoteCmd::Add { name, url } => {
            let mut hosts = Hosts::load(paths)?;
            let host = serde_json::to_value(hosts.add(name, url)?).unwrap_or(Value::Null);
            hosts.save(paths)?;
            match probe(paths, name).await {
                Ok(test) => {
                    let v = json!({ "host": host, "test": test });
                    out.ok(&v, |v| {
                        format!("Added host {name}.\n{}", test_text(&v["test"]))
                    });
                    Ok(())
                }
                Err(mut e) => {
                    // The check failed: forget the host again.
                    if let Ok(mut hosts) = Hosts::load(paths)
                        && hosts.remove(name).is_ok()
                    {
                        let _ = hosts.save(paths);
                    }
                    e.message = format!("host '{name}' was not saved: {}", e.message);
                    Err(e)
                }
            }
        }
        RemoteCmd::Ls => {
            let hosts = Hosts::load(paths)?;
            let v = serde_json::to_value(hosts.list()).unwrap_or(Value::Null);
            out.ok(&v, hosts_text);
            Ok(())
        }
        RemoteCmd::Rm { name } => {
            let mut hosts = Hosts::load(paths)?;
            hosts.remove(name)?;
            hosts.save(paths)?;
            out.ok(&json!({ "removed": name }), |_| {
                format!("Removed host {name}.")
            });
            Ok(())
        }
        RemoteCmd::Test { name } => {
            let v = probe(paths, name).await?;
            out.ok(&v, test_text);
            Ok(())
        }
        // Needs the connection to the device's host: `main::run` handles it.
        RemoteCmd::Adb { .. } => Err(JidrError::unexpected(
            "`remote adb` runs with a host connection",
        )),
    }
}

/// `device list --all-hosts`: this machine's devices (`local`) and those of
/// every saved host, asked in parallel. A host that doesn't answer is listed
/// under `unreachable` and doesn't fail the command; an error of `local`
/// does. Every device carries its `host` (null for this machine).
pub async fn list_all_hosts(paths: &JidrPaths, local: &Client, out: Out) -> JidrResult<()> {
    let hosts = Hosts::load(paths)?;
    let mut asking = JoinSet::new();
    for h in hosts.list() {
        let (paths, name) = (paths.clone(), h.name.clone());
        asking.spawn(async move {
            let answer = tokio::time::timeout(ALL_HOSTS_TIMEOUT, async {
                connect(&paths, &name)
                    .await?
                    .call("device.list", json!({}))
                    .await
            })
            .await
            .unwrap_or_else(|_| Err(JidrError::unexpected("the host did not answer in time")));
            (name, answer)
        });
    }
    let mut devices = tag_host(local.call("device.list", json!({})).await?, None);
    let mut answers: HashMap<String, JidrResult<Value>> = HashMap::new();
    while let Some(joined) = asking.join_next().await {
        if let Ok((name, answer)) = joined {
            answers.insert(name, answer);
        }
    }
    let mut unreachable = Vec::new();
    for h in hosts.list() {
        let answer = answers
            .remove(&h.name)
            .unwrap_or_else(|| Err(JidrError::unexpected("asking the host failed")));
        match answer {
            Ok(list) => devices.extend(tag_host(list, Some(&h.name))),
            Err(e) => unreachable.push(json!({
                "host": h.name,
                "error": { "code": e.code, "message": e.message, "data": e.data },
            })),
        }
    }
    let v = json!({ "devices": devices, "unreachable": unreachable });
    out.ok(&v, output::all_hosts_devices);
    Ok(())
}

/// The devices of one `device.list` answer, each with the `host` it lives on.
fn tag_host(list: Value, host: Option<&str>) -> Vec<Value> {
    let Value::Array(devices) = list else {
        return Vec::new();
    };
    devices
        .into_iter()
        .map(|mut d| {
            d["host"] = host.map_or(Value::Null, |h| json!(h));
            d
        })
        .collect()
}

/// Connects to a saved host (ssh, `dial`, `hello`) and reads what `remote test` reports.
async fn probe(paths: &JidrPaths, name: &str) -> JidrResult<Value> {
    let c = connect(paths, name).await?;
    let hello = c.daemon();
    let devices = c.call("device.list", json!({})).await?;
    let list = devices.as_array().map(Vec::as_slice).unwrap_or_default();
    let running = list
        .iter()
        .filter(|d| d["status"]["state"] == "running")
        .count();
    // An older server may lack it; the rest of the report still stands.
    let budget = c.call("host.budget", json!({})).await.ok();
    Ok(json!({
        "host": name,
        "ssh": "ok",
        "version": hello.version,
        "protocol": hello.protocol,
        "server": hello.host,
        "devices": list.len(),
        "running": running,
        "budget": budget,
    }))
}

fn hosts_text(v: &Value) -> String {
    let rows: Vec<Vec<String>> = v
        .as_array()
        .into_iter()
        .flatten()
        .map(|h| {
            ["name", "url", "added_at"]
                .iter()
                .map(|k| h[k].as_str().unwrap_or_default().to_owned())
                .collect()
        })
        .collect();
    if rows.is_empty() {
        return "No remote hosts. Save one with `jidr remote add <name> ssh://user@host`.".into();
    }
    output::table(&["NAME", "URL", "ADDED"], rows)
}

fn test_text(v: &Value) -> String {
    let s = |v: &Value| v.as_str().unwrap_or("?").to_owned();
    let server = &v["server"];
    let machine = if server.is_null() {
        String::new()
    } else {
        format!(
            ", {} on {} {}",
            s(&server["name"]),
            s(&server["os"]),
            s(&server["arch"])
        )
    };
    let mut text = format!(
        "{}: ssh ok, jidr {} (protocol {}){machine}\n{} devices, {} running",
        s(&v["host"]),
        s(&v["version"]),
        s(&v["protocol"]),
        v["devices"],
        v["running"],
    );
    if !v["budget"].is_null() {
        let budget = output::budget(&v["budget"]);
        text.push('\n');
        text.push_str(budget.lines().next().unwrap_or_default());
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::Cli;
    use clap::Parser;

    fn hosts() -> Hosts {
        let mut h = Hosts::default();
        h.add("mini", "ssh://me@mini.local").unwrap();
        h.add("lab", "ssh://lab").unwrap();
        h
    }

    fn parse(args: &[&str]) -> Cmd {
        let mut argv = vec!["jidr"];
        argv.extend_from_slice(args);
        Cli::try_parse_from(argv).unwrap().cmd
    }

    fn routed(args: &[&str], flag: Option<&str>) -> (JidrResult<Option<String>>, Cmd) {
        let mut cmd = parse(args);
        let r = route_with(&mut cmd, flag, || Ok(hosts()));
        (r, cmd)
    }

    #[test]
    fn a_host_prefix_picks_the_host_and_is_stripped() {
        let (r, mut cmd) = routed(&["device", "details", "mini/Pixel"], None);
        assert_eq!(r.unwrap().as_deref(), Some("mini"));
        assert_eq!(cmd.device_mut().map(|d| d.as_str()), Some("Pixel"));
    }

    #[test]
    fn a_plain_name_stays_local_and_loads_no_hosts() {
        let mut cmd = parse(&["device", "details", "Pixel"]);
        let r = route_with(&mut cmd, None, || panic!("hosts.json was read"));
        assert_eq!(r.unwrap(), None);
    }

    #[test]
    fn a_file_argument_is_never_taken_for_a_host() {
        let (r, mut cmd) = routed(&["install", "Pixel", "mini/app.apk"], None);
        assert_eq!(r.unwrap(), None);
        let Cmd::Install { device, apk, .. } = &cmd else {
            panic!("not install");
        };
        assert_eq!(
            (device.as_str(), apk.to_str()),
            ("Pixel", Some("mini/app.apk"))
        );
        assert_eq!(cmd.device_mut().map(|d| d.as_str()), Some("Pixel"));
    }

    #[test]
    fn the_flag_is_the_host_of_plain_names() {
        let (r, mut cmd) = routed(&["device", "details", "Pixel"], Some("lab"));
        assert_eq!(r.unwrap().as_deref(), Some("lab"));
        assert_eq!(cmd.device_mut().map(|d| d.as_str()), Some("Pixel"));
        let (r, _) = routed(&["device", "list"], Some("lab"));
        assert_eq!(r.unwrap().as_deref(), Some("lab"));
    }

    #[test]
    fn the_flag_and_another_hosts_device_conflict() {
        let (r, _) = routed(&["device", "details", "mini/Pixel"], Some("lab"));
        assert_eq!(r.unwrap_err().code, ErrorCode::Usage);
        let (r, _) = routed(&["device", "details", "mini/Pixel"], Some("mini"));
        assert_eq!(r.unwrap().as_deref(), Some("mini"));
    }

    #[test]
    fn name_lists_are_resolved_together() {
        let (r, mut cmd) = routed(&["device", "stop", "mini/A", "mini/B"], None);
        assert_eq!(r.unwrap().as_deref(), Some("mini"));
        assert_eq!(*cmd.device_names_mut(), ["A", "B"]);
        for args in [
            ["device", "stop", "mini/A", "lab/B"],
            ["device", "stop", "mini/A", "B"],
        ] {
            let (r, _) = routed(&args, None);
            assert_eq!(r.unwrap_err().code, ErrorCode::Usage, "{args:?}");
        }
    }

    #[test]
    fn host_colon_device_and_an_empty_device_are_refused() {
        for name in ["mini:Pixel", "mini/"] {
            let (r, _) = routed(&["device", "details", name], None);
            assert_eq!(r.unwrap_err().code, ErrorCode::Usage, "{name}");
        }
        // An adb serial keeps its colon.
        let (r, _) = routed(&["device", "details", "192.168.1.5:5555"], None);
        assert_eq!(r.unwrap(), None);
    }

    #[test]
    fn an_unknown_flag_host_is_not_found() {
        let (r, _) = routed(&["device", "list"], Some("nope"));
        assert_eq!(r.unwrap_err().code, ErrorCode::NotFound);
    }

    #[test]
    fn call_reads_params_device() {
        let params = r#"{"device":"mini/Pixel","x":1}"#;
        let (r, cmd) = routed(&["call", "input.tap", params], None);
        assert_eq!(r.unwrap().as_deref(), Some("mini"));
        let Cmd::Call { params, .. } = cmd else {
            panic!("not call");
        };
        let v: Value = serde_json::from_str(&params.unwrap()).unwrap();
        assert_eq!(v, json!({ "device": "Pixel", "x": 1 }));
    }

    #[test]
    fn machine_commands_refuse_a_host() {
        for args in [
            &["doctor"][..],
            &["uninstall", "--yes"],
            &["daemon", "stop"],
            &["daemon", "run"],
            &["daemon"],
        ] {
            let (r, _) = routed(args, Some("mini"));
            assert_eq!(r.unwrap_err().code, ErrorCode::Usage, "{args:?}");
            let (r, _) = routed(args, None);
            assert_eq!(r.unwrap(), None, "{args:?}");
        }
        let (r, _) = routed(&["daemon", "status"], Some("mini"));
        assert_eq!(r.unwrap().as_deref(), Some("mini"));
    }

    #[test]
    fn all_hosts_stays_local_and_refuses_a_host() {
        let (r, _) = routed(&["device", "list", "--all-hosts"], None);
        assert_eq!(r.unwrap(), None);
        let (r, _) = routed(&["device", "ls", "--all-hosts"], Some("mini"));
        assert_eq!(r.unwrap_err().code, ErrorCode::Usage);
    }

    #[test]
    fn remote_commands_ignore_the_host() {
        let (r, _) = routed(&["remote", "ls"], Some("mini"));
        assert_eq!(r.unwrap(), None);
    }

    #[test]
    fn only_remote_stale_errors_are_rewritten() {
        let remote = JidrError::new(ErrorCode::DaemonStale, "protocol differs")
            .with_data(json!({ "remote": true }));
        let e = stale_message(remote, "mini");
        assert!(is_remote_stale(&e));
        assert!(
            e.message.contains("upgrade jidr on the older side"),
            "{e:?}"
        );
        let local = JidrError::new(ErrorCode::DaemonStale, "restart the daemon")
            .with_data(json!({ "remote": false }));
        assert!(!is_remote_stale(&local));
        assert_eq!(stale_message(local, "mini").message, "restart the daemon");
    }
}
