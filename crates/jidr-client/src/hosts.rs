//! The remote hosts a client knows: `hosts.json` in the data directory (D53).
//!
//! Each entry is `{name, url, added_at}` with `url` as `ssh://[user@]host[:port]`,
//! or `jidr://host[:port]` plus the server's key `pin` (D57).
//! Reading and writing never touch the network.

use std::path::Path;

use chrono::{DateTime, Utc};
use jidr_core::{ErrorCode, JidrError, JidrPaths, JidrResult, ResultExt};
use serde::{Deserialize, Serialize};

/// One saved host.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Host {
    pub name: String,
    pub url: String,
    pub added_at: DateTime<Utc>,
    /// The server's key pin (`sha256:<64 hex>`) of a `jidr://` host; absent
    /// for `ssh://` hosts, so their entries stay as phase 1 wrote them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pin: Option<String>,
}

impl Host {
    /// Where the host's connection goes. A `jidr://` host needs a valid `pin`.
    pub fn target(&self) -> JidrResult<Target> {
        let target = Target::parse(&self.url)?;
        if let Target::Tls { .. } = target {
            let pin = self.pin.as_deref().ok_or_else(|| {
                JidrError::usage("a jidr:// host needs the server's key pin from a pairing token")
            })?;
            jidr_tls::Pin::parse(pin)?;
        }
        Ok(target)
    }
}

/// `ssh` or `tls`: how a saved host with this URL is reached.
pub fn transport(url: &str) -> &'static str {
    if url.starts_with("jidr://") {
        "tls"
    } else {
        "ssh"
    }
}

/// The port of a `jidr://` URL that names none: the TLS listener's default.
pub const DEFAULT_TLS_PORT: u16 = 7444;

/// Where a host's connection goes: the parsed form of its `url`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    /// `ssh://[user@]host[:port]`: `ssh ... jidr daemon dial` (D53).
    Ssh(SshTarget),
    /// `jidr://host[:port]` or `jidr://[v6][:port]`: the server's TLS
    /// listener (D57). An IPv6 `host` is kept without its brackets.
    Tls { host: String, port: u16 },
}

impl Target {
    /// Parses `ssh://…` (as [`SshTarget::parse`]), `jidr://host[:port]` and
    /// `jidr://[v6][:port]`; a `jidr://` URL without a port gets 7444.
    pub fn parse(url: &str) -> JidrResult<Self> {
        if url.starts_with("ssh://") {
            return SshTarget::parse(url).map(Self::Ssh);
        }
        let bad = |why: &str| {
            JidrError::usage(format!(
                "'{url}' is not a host URL ({why}); use ssh://user@host or jidr://host:port"
            ))
        };
        let rest = url
            .strip_prefix("jidr://")
            .ok_or_else(|| bad("it must start with ssh:// or jidr://"))?;
        let (host, port) = if let Some(v6) = rest.strip_prefix('[') {
            let (addr, after) = v6
                .split_once(']')
                .ok_or_else(|| bad("the IPv6 address has no closing ]"))?;
            if addr.parse::<std::net::Ipv6Addr>().is_err() {
                return Err(bad("the address in brackets is not an IPv6 address"));
            }
            let port = match after {
                "" => None,
                p => Some(
                    p.strip_prefix(':')
                        .ok_or_else(|| bad("only :port may follow the IPv6 address"))?,
                ),
            };
            (addr, port)
        } else {
            let (host, port) = match rest.split_once(':') {
                Some((h, p)) => (h, Some(p)),
                None => (rest, None),
            };
            if !is_ssh_word(host) {
                return Err(bad(
                    "the host name is empty or has unexpected characters; IPv6 goes in brackets",
                ));
            }
            (host, port)
        };
        let port = match port {
            None => DEFAULT_TLS_PORT,
            Some(p) => p
                .parse::<u16>()
                .ok()
                .filter(|p| *p != 0)
                .ok_or_else(|| bad("the port is not a number from 1 to 65535"))?,
        };
        Ok(Self::Tls {
            host: host.to_owned(),
            port,
        })
    }
}

/// Where `ssh` connects: the parsed form of a host's `url`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SshTarget {
    pub user: Option<String>,
    pub host: String,
    pub port: Option<u16>,
}

impl SshTarget {
    /// Parses `ssh://[user@]host[:port]`.
    pub fn parse(url: &str) -> JidrResult<Self> {
        let bad = |why: &str| {
            JidrError::usage(format!(
                "'{url}' is not a host URL ({why}); use ssh://user@host or ssh://user@host:port"
            ))
        };
        let rest = url
            .strip_prefix("ssh://")
            .ok_or_else(|| bad("it must start with ssh://"))?;
        let (user, hostport) = match rest.split_once('@') {
            Some((u, h)) => (Some(u), h),
            None => (None, rest),
        };
        if let Some(u) = user
            && !is_ssh_word(u)
        {
            return Err(bad("the user name has characters ssh would not accept"));
        }
        let (host, port) = match hostport.split_once(':') {
            Some((h, p)) => {
                let port = p
                    .parse::<u16>()
                    .ok()
                    .filter(|p| *p != 0)
                    .ok_or_else(|| bad("the port is not a number from 1 to 65535"))?;
                (h, Some(port))
            }
            None => (hostport, None),
        };
        if !is_ssh_word(host) {
            return Err(bad("the host name is empty or has unexpected characters"));
        }
        Ok(Self {
            user: user.map(str::to_owned),
            host: host.to_owned(),
            port,
        })
    }

    /// The `[user@]host` argument for `ssh` (the port goes in `-p`).
    pub fn destination(&self) -> String {
        match &self.user {
            Some(u) => format!("{u}@{}", self.host),
            None => self.host.clone(),
        }
    }
}

/// A user or host name for `ssh`: it can't start with `-` (that would be an
/// option) and holds only characters that need no quoting.
fn is_ssh_word(s: &str) -> bool {
    !s.is_empty()
        && !s.starts_with('-')
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

/// A host's short name: the rules live in `jidr-core`, so the daemon checks
/// paired TLS clients' names the same way (D57).
pub use jidr_core::check_host_name;

/// The error for a host name already in `hosts.json`.
pub(crate) fn name_taken(name: &str) -> JidrError {
    JidrError::usage(format!(
        "a host named '{name}' already exists; remove it first"
    ))
}

/// The names MCP's `host` param gives a meaning, with that meaning: refused
/// for a new host (D58). [`Hosts::load`] doesn't check them, so an older
/// entry with one still loads and is reached through its `name/` prefix.
const RESERVED_NAMES: [(&str, &str); 2] = [
    ("any", "any host, in MCP's placement"),
    ("local", "this machine, in MCP"),
];

pub(crate) fn check_new_host_name(name: &str) -> JidrResult<()> {
    match RESERVED_NAMES
        .iter()
        .find(|(r, _)| name.eq_ignore_ascii_case(r))
    {
        Some((_, means)) => Err(JidrError::usage(format!(
            "'{name}' is reserved: it means {means}; pick another name"
        ))),
        None => Ok(()),
    }
}

/// The contents of `hosts.json`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hosts {
    hosts: Vec<Host>,
}

impl Hosts {
    /// Reads `hosts.json`; a missing file is an empty list. A file that
    /// can't be read or has an invalid entry is an error, so a later `save`
    /// never overwrites what the user wrote by hand.
    pub fn load(paths: &JidrPaths) -> JidrResult<Self> {
        Self::load_from(&paths.hosts_file())
    }

    fn load_from(file: &Path) -> JidrResult<Self> {
        let text = match std::fs::read_to_string(file) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(e) => {
                return Err(JidrError::unexpected(format!("{}: {e}", file.display())));
            }
        };
        let hosts: Self = serde_json::from_str(&text)
            .ctx(ErrorCode::Usage, format!("{} is not valid", file.display()))?;
        let mut seen = std::collections::HashSet::new();
        for h in &hosts.hosts {
            check_host_name(&h.name)
                .and_then(|()| h.target().map(drop))
                .map_err(|e| {
                    JidrError::usage(format!(
                        "{}: host '{}': {}",
                        file.display(),
                        h.name,
                        e.message
                    ))
                })?;
            if !seen.insert(h.name.as_str()) {
                return Err(JidrError::usage(format!(
                    "{}: host '{}' appears twice",
                    file.display(),
                    h.name
                )));
            }
        }
        Ok(hosts)
    }

    /// Writes `hosts.json` through a temporary file and a rename, so a
    /// crash never leaves half a file.
    pub fn save(&self, paths: &JidrPaths) -> JidrResult<()> {
        let file = paths.hosts_file();
        let text =
            serde_json::to_string_pretty(self).ctx(ErrorCode::Unexpected, "encoding hosts.json")?;
        let fail = |e: std::io::Error| JidrError::unexpected(format!("{}: {e}", file.display()));
        if let Some(dir) = file.parent() {
            std::fs::create_dir_all(dir).map_err(fail)?;
        }
        let tmp = file.with_extension("json.tmp");
        std::fs::write(&tmp, text)
            .and_then(|()| std::fs::rename(&tmp, &file))
            .map_err(fail)
    }

    /// Adds a host. The name must be valid and unused, the URL `ssh://` (a
    /// `jidr://` host needs a pin: [`add_paired`](Self::add_paired)).
    pub fn add(&mut self, name: &str, url: &str) -> JidrResult<&Host> {
        check_host_name(name)?;
        check_new_host_name(name)?;
        let host = Host {
            name: name.to_owned(),
            url: url.to_owned(),
            added_at: Utc::now(),
            pin: None,
        };
        host.target()?;
        self.push(host)
    }

    /// Adds a `jidr://` host paired with the server whose key is `pin`
    /// (D57). The name must be valid and unused.
    pub fn add_paired(&mut self, name: &str, url: &str, pin: &jidr_tls::Pin) -> JidrResult<&Host> {
        check_host_name(name)?;
        check_new_host_name(name)?;
        let host = Host {
            name: name.to_owned(),
            url: url.to_owned(),
            added_at: Utc::now(),
            pin: Some(pin.to_string()),
        };
        if let Target::Ssh(_) = host.target()? {
            return Err(JidrError::usage(format!(
                "'{url}' is an ssh:// URL; only a jidr:// host is paired"
            )));
        }
        self.push(host)
    }

    fn push(&mut self, host: Host) -> JidrResult<&Host> {
        if self.get(&host.name).is_some() {
            return Err(name_taken(&host.name));
        }
        self.hosts.push(host);
        Ok(&self.hosts[self.hosts.len() - 1])
    }

    /// Removes a host and returns it.
    pub fn remove(&mut self, name: &str) -> JidrResult<Host> {
        match self.hosts.iter().position(|h| h.name == name) {
            Some(i) => Ok(self.hosts.remove(i)),
            None => Err(JidrError::not_found(format!("no host named '{name}'"))),
        }
    }

    pub fn get(&self, name: &str) -> Option<&Host> {
        self.hosts.iter().find(|h| h.name == name)
    }

    /// The hosts in the order they were added.
    pub fn list(&self) -> &[Host] {
        &self.hosts
    }
}
