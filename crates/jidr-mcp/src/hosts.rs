//! The hosts one MCP server serves (D58): this machine and every host in
//! `hosts.json`, each connected on first use, or only X under `--host X`.
//!
//! A device name routes by its `host/` prefix (`Hosts::resolve`): `mini/Pixel`
//! goes to `mini` as `Pixel`, any other name stays on this machine (or on X).

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use jidr_client::Client;
use jidr_client::hosts::Hosts;
use jidr_client::resolve::Resolved;
use jidr_client::ssh::SshOptions;
use jidr_core::{JidrError, JidrPaths, JidrResult};
use serde_json::{Value, json};
use tokio::sync::OnceCell;

/// The client name MCP gives the connections it opens.
const CLIENT_NAME: &str = "mcp";

/// Told about a saved host's client once, right after its first connect
/// (MCP starts the host's lease renewal there).
pub type OnConnect = Box<dyn Fn(&str, &Arc<Client>) + Send + Sync>;

/// The clients one MCP server calls, by host.
pub struct Targets {
    /// This machine's client: where plain names and the machine-wide tools
    /// go. `None` under `--host X`. [`Targets::single`] puts its one client
    /// here.
    local: Option<Arc<Client>>,
    /// `--host X`: the only host served.
    only: Option<String>,
    /// The saved hosts; `None` for [`Targets::single`], which never reads
    /// `hosts.json`.
    saved: Option<Saved>,
    /// Called with each saved host's client when its cell is first filled
    /// by a connect (not for X's, which [`Targets::only`] is given).
    on_connect: Option<OnConnect>,
}

struct Saved {
    paths: JidrPaths,
    ssh: SshOptions,
    /// The copy of `hosts.json` routing uses; `None` until a name first needs
    /// it (or while the file fails to load).
    hosts: Mutex<Option<Hosts>>,
    /// One cell per host. The mutex is held only to get or insert a cell,
    /// never across a connect; racing calls share the cell's one connect,
    /// and a failed connect leaves it empty, so the next call retries.
    remote: Mutex<HashMap<String, Arc<OnceCell<Arc<Client>>>>>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl std::fmt::Debug for Targets {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Targets")
            .field("local", &self.local.is_some())
            .field("only", &self.only)
            .finish_non_exhaustive()
    }
}

impl Targets {
    /// Serves `client` alone with no saved hosts: every name goes to it as
    /// given, a `host/` prefix included (MCP before D58).
    pub fn single(client: Client) -> Self {
        Self {
            local: Some(Arc::new(client)),
            only: None,
            saved: None,
            on_connect: None,
        }
    }

    /// This machine (`local`) and every host saved in `paths`' `hosts.json`,
    /// each connected with `ssh` on first use.
    pub fn all(local: Client, paths: JidrPaths, ssh: SshOptions) -> Self {
        Self {
            local: Some(Arc::new(local)),
            only: None,
            saved: Some(Saved::new(paths, ssh)),
            on_connect: None,
        }
    }

    /// Only the saved host `host` (`jidr mcp --host X`), through `client`,
    /// already connected to it.
    pub fn only(host: &str, client: Client, paths: JidrPaths) -> Self {
        let saved = Saved::new(paths, SshOptions::default());
        lock(&saved.remote).insert(
            host.to_owned(),
            Arc::new(OnceCell::new_with(Some(Arc::new(client)))),
        );
        Self {
            local: None,
            only: Some(host.to_owned()),
            saved: Some(saved),
            on_connect: None,
        }
    }

    /// Calls `f` with each saved host's client right after its first
    /// connect, once per host.
    pub(crate) fn on_connect(&mut self, f: OnConnect) {
        self.on_connect = Some(f);
    }

    /// Where `device` goes: `(host, name)` with the `host/` prefix removed;
    /// `host: None` is this machine. Under `--host X` every name goes to X,
    /// and a prefix naming another saved host is `usage`. `hosts.json` is
    /// read again when a prefix isn't in the copy held, so a host saved
    /// while MCP runs is reached; a file that fails to load fails this call.
    pub fn route(&self, device: &str) -> JidrResult<(Option<String>, String)> {
        let plain = (self.only.clone(), device.to_owned());
        let Some(saved) = &self.saved else {
            return Ok(plain);
        };
        // Only a `/` or a `:` can name a host: other names never read the file.
        if !device.contains('/') && !device.contains(':') {
            return Ok(plain);
        }
        let mut held = lock(&saved.hosts);
        let unknown = |h: &Hosts| {
            device
                .split_once('/')
                .is_some_and(|(prefix, _)| h.get(prefix).is_none())
        };
        if held.as_ref().is_none_or(unknown) {
            *held = Some(Hosts::load(&saved.paths)?);
        }
        let Some(hosts) = held.as_ref() else {
            return Ok(plain);
        };
        match hosts.resolve(device)? {
            Resolved::Local(name) => Ok((self.only.clone(), name.to_owned())),
            Resolved::Remote { host, device } => match &self.only {
                Some(only) if *only != host.name => Err(serves_only(only)),
                _ => Ok((Some(host.name.clone()), device.to_owned())),
            },
        }
    }

    /// The client of `host`, connecting on first use; `None` is this
    /// machine (X under `--host X`).
    pub async fn client(&self, host: Option<&str>) -> JidrResult<Arc<Client>> {
        let host = match (host, &self.local) {
            (None, Some(local)) => return Ok(local.clone()),
            (None, None) => self.only.as_deref().unwrap_or_default(),
            (Some(h), _) => h,
        };
        if let Some(only) = &self.only
            && only != host
        {
            return Err(serves_only(only));
        }
        let Some(saved) = &self.saved else {
            return Err(JidrError::not_found(format!("no host named '{host}'")));
        };
        let cell = lock(&saved.remote)
            .entry(host.to_owned())
            .or_default()
            .clone();
        cell.get_or_try_init(|| async {
            let client = Arc::new(
                Client::connect_host_with(&saved.paths, host, CLIENT_NAME, &saved.ssh).await?,
            );
            if let Some(f) = &self.on_connect {
                f(host, &client);
            }
            Ok(client)
        })
        .await
        .cloned()
    }

    /// The client that holds this session's leases and runs the
    /// machine-wide tools: this machine's, or X's under `--host X`.
    pub fn home(&self) -> Option<Arc<Client>> {
        if let Some(local) = &self.local {
            return Some(local.clone());
        }
        let only = self.only.as_deref()?;
        let saved = self.saved.as_ref()?;
        lock(&saved.remote).get(only)?.get().cloned()
    }

    /// The saved host the home client reaches: X under `--host X`, `None`
    /// when home is this machine.
    pub fn home_host(&self) -> Option<&str> {
        self.only.as_deref()
    }

    /// The host a tool's `host` param names: `None` when it isn't given is
    /// home ([`home_host`](Self::home_host)); `"local"` is this machine
    /// (`None`; `usage` under `--host X`); a saved host's name is that host.
    /// `"any"` is `usage`: only `pool_get` and `simulator_lease` place.
    /// Both words are matched ignoring ASCII case, as `jidr remote add`
    /// reserves them.
    pub fn host_param(&self, host: Option<&str>) -> JidrResult<Option<String>> {
        match host {
            None => Ok(self.only.clone()),
            Some(h) if h.eq_ignore_ascii_case("any") => Err(JidrError::usage(
                "host \"any\" only places pool_get and simulator_lease; name a saved host, or \"local\" for this machine",
            )),
            Some(h) if h.eq_ignore_ascii_case("local") => match &self.only {
                Some(only) => Err(serves_only(only)),
                None => Ok(None),
            },
            Some(h) => Ok(Some(h.to_owned())),
        }
    }

    /// Whether this server serves this machine: not under `--host X`.
    pub fn serves_this_machine(&self) -> bool {
        self.local.is_some()
    }

    /// The saved hosts this server serves, by name: X under `--host X`, else
    /// every host in `hosts.json`, read again so a host saved while MCP runs
    /// is in; none for [`Targets::single`]. Never connects.
    pub fn served(&self) -> JidrResult<Vec<String>> {
        if let Some(only) = &self.only {
            return Ok(vec![only.clone()]);
        }
        let Some(saved) = &self.saved else {
            return Ok(Vec::new());
        };
        let hosts = Hosts::load(&saved.paths)?;
        Ok(hosts.list().iter().map(|h| h.name.clone()).collect())
    }

    /// The saved hosts that have a client (connected once), by name, whether
    /// or not the link is up now; under `--host X`, X. Never connects.
    pub fn opened(&self) -> Vec<(String, Arc<Client>)> {
        let Some(saved) = &self.saved else {
            return Vec::new();
        };
        let mut opened: Vec<(String, Arc<Client>)> = lock(&saved.remote)
            .iter()
            .filter_map(|(name, cell)| Some((name.clone(), cell.get()?.clone())))
            .collect();
        opened.sort_by(|a, b| a.0.cmp(&b.0));
        opened
    }

    /// Whether `host` (`None`: this machine) has a client whose connection
    /// is up now. A host never connected is not.
    pub fn connected(&self, host: Option<&str>) -> bool {
        let client = match host {
            None => self.home(),
            Some(h) => self
                .saved
                .as_ref()
                .and_then(|s| lock(&s.remote).get(h)?.get().cloned()),
        };
        client.is_some_and(|c| c.is_connected())
    }
}

impl Saved {
    fn new(paths: JidrPaths, ssh: SshOptions) -> Self {
        Self {
            paths,
            ssh,
            hosts: Mutex::new(None),
            remote: Mutex::new(HashMap::new()),
        }
    }
}

/// Whether a tool's `host` param asks MCP to pick the host (`"any"`,
/// ignoring ASCII case, like [`Targets::host_param`]).
pub fn is_any(host: Option<&str>) -> bool {
    host.is_some_and(|h| h.eq_ignore_ascii_case("any"))
}

/// A host other than X named under `--host X`.
fn serves_only(only: &str) -> JidrError {
    JidrError::usage(format!(
        "this MCP server serves only {only}; start `jidr mcp` without --host for every host"
    ))
}

/// `e` with `data.host`, so the agent knows which host answered. An existing
/// `data.host` (an `ssh` error has one) is kept; a `data` that isn't an
/// object is left as it is.
pub fn on_host(mut e: JidrError, host: &str) -> JidrError {
    match &mut e.data {
        None => e.data = Some(json!({ "host": host })),
        Some(Value::Object(o)) => {
            o.entry("host").or_insert_with(|| json!(host));
        }
        Some(_) => {}
    }
    e
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn errors_say_which_host() {
        let e = on_host(JidrError::not_found("no device"), "mini");
        assert_eq!(e.data, Some(json!({ "host": "mini" })));
        let e = on_host(
            JidrError::unexpected("x").with_data(json!({ "ssh": "auth" })),
            "mini",
        );
        assert_eq!(e.data, Some(json!({ "ssh": "auth", "host": "mini" })));
        let e = on_host(
            JidrError::unexpected("x").with_data(json!({ "host": "lab" })),
            "mini",
        );
        assert_eq!(e.data, Some(json!({ "host": "lab" })), "kept");
    }

    fn saved(dir: &std::path::Path, names: &[&str]) -> JidrPaths {
        let paths = JidrPaths::under(dir);
        let mut hosts = Hosts::default();
        for n in names {
            hosts.add(n, &format!("ssh://me@{n}.test")).unwrap();
        }
        hosts.save(&paths).unwrap();
        paths
    }

    /// Routing never connects, so a `Targets` without a local client is
    /// enough: [`Targets::only`] needs one, so these use the saved hosts alone.
    fn targets(paths: JidrPaths, only: Option<&str>) -> Targets {
        Targets {
            local: None,
            only: only.map(str::to_owned),
            saved: Some(Saved::new(paths, SshOptions::default())),
            on_connect: None,
        }
    }

    #[test]
    fn routes_names_by_their_host_prefix() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = saved(tmp.path(), &["mini", "lab"]);
        let t = targets(paths.clone(), None);
        let r = |d: &str| t.route(d);
        assert_eq!(r("Pixel").unwrap(), (None, "Pixel".into()));
        assert_eq!(
            r("mini/Pixel").unwrap(),
            (Some("mini".into()), "Pixel".into())
        );
        assert_eq!(r("lab/R5CT").unwrap(), (Some("lab".into()), "R5CT".into()));
        assert_eq!(r("nohost/x").unwrap(), (None, "nohost/x".into()));
        assert_eq!(r("10.0.0.5:5555").unwrap(), (None, "10.0.0.5:5555".into()));
        assert_eq!(
            r("mini:Pixel").unwrap_err().code,
            jidr_core::ErrorCode::Usage
        );

        // Saved later: found once its prefix isn't in the copy held.
        let mut hosts = Hosts::load(&paths).unwrap();
        hosts.add("late", "ssh://me@late.test").unwrap();
        hosts.save(&paths).unwrap();
        assert_eq!(r("late/x").unwrap(), (Some("late".into()), "x".into()));

        // A broken file fails the call that needs it, not plain names.
        std::fs::write(paths.hosts_file(), "{").unwrap();
        assert!(r("other/x").is_err());
        assert_eq!(r("Pixel").unwrap(), (None, "Pixel".into()));
    }

    #[test]
    fn routes_everything_to_the_only_host() {
        let tmp = tempfile::tempdir().unwrap();
        let t = targets(saved(tmp.path(), &["mini", "lab"]), Some("mini"));
        assert_eq!(
            t.route("Pixel").unwrap(),
            (Some("mini".into()), "Pixel".into())
        );
        assert_eq!(
            t.route("mini/Pixel").unwrap(),
            (Some("mini".into()), "Pixel".into())
        );
        let e = t.route("lab/Pixel").unwrap_err();
        assert_eq!(e.code, jidr_core::ErrorCode::Usage);
        assert!(e.message.contains("serves only mini"), "{e:?}");
    }

    #[test]
    fn host_params_name_this_machine_or_a_saved_host() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = saved(tmp.path(), &["mini", "lab"]);
        let all = targets(paths.clone(), None);
        assert_eq!(all.host_param(None).unwrap(), None);
        assert_eq!(all.host_param(Some("local")).unwrap(), None);
        assert_eq!(all.host_param(Some("Local")).unwrap(), None);
        assert_eq!(all.host_param(Some("mini")).unwrap(), Some("mini".into()));
        for any in ["any", "ANY"] {
            let e = all.host_param(Some(any)).unwrap_err();
            assert_eq!(e.code, jidr_core::ErrorCode::Usage);
            assert!(e.message.contains("pool_get"), "{e:?}");
        }

        assert!(is_any(Some("Any")) && !is_any(Some("mini")) && !is_any(None));

        let only = targets(paths, Some("mini"));
        assert_eq!(only.home_host(), Some("mini"));
        assert_eq!(only.host_param(None).unwrap(), Some("mini".into()));
        let e = only.host_param(Some("local")).unwrap_err();
        assert!(e.message.contains("serves only mini"), "{e:?}");
        assert!(only.opened().is_empty(), "nothing connected yet");
    }

    #[test]
    fn serves_every_saved_host_or_only_x() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = saved(tmp.path(), &["mini", "lab"]);
        let all = targets(paths.clone(), None);
        assert_eq!(all.served().unwrap(), ["mini", "lab"]);
        assert!(!all.serves_this_machine(), "no local client here");

        // Saved later: served at once.
        let mut hosts = Hosts::load(&paths).unwrap();
        hosts.add("late", "ssh://me@late.test").unwrap();
        hosts.save(&paths).unwrap();
        assert_eq!(all.served().unwrap(), ["mini", "lab", "late"]);

        assert_eq!(targets(paths, Some("mini")).served().unwrap(), ["mini"]);
    }
}
