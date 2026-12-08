//! The remote hosts a client knows: `hosts.json` in the data directory (D53).
//!
//! Each entry is `{name, url, added_at}` with `url` as `ssh://[user@]host[:port]`.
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

/// A host's short name: what comes before the `/` in `mini/Pixel`.
pub fn check_host_name(name: &str) -> JidrResult<()> {
    let ok = !name.is_empty()
        && name.len() <= 63
        && name.starts_with(|c: char| c.is_ascii_alphanumeric())
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'));
    if ok {
        Ok(())
    } else {
        Err(JidrError::usage(format!(
            "'{name}' is not a host name: use letters, digits, '.', '_' and '-' (at most 63, starting with a letter or digit)"
        )))
    }
}

/// The names MCP's `host` param gives a meaning, with that meaning: refused
/// for a new host (D58). [`Hosts::load`] doesn't check them, so an older
/// entry with one still loads and is reached through its `name/` prefix.
const RESERVED_NAMES: [(&str, &str); 2] = [
    ("any", "any host, in MCP's placement"),
    ("local", "this machine, in MCP"),
];

fn check_new_host_name(name: &str) -> JidrResult<()> {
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
                .and_then(|()| SshTarget::parse(&h.url).map(drop))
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

    /// Adds a host. The name must be valid and unused, the URL `ssh://`.
    pub fn add(&mut self, name: &str, url: &str) -> JidrResult<&Host> {
        check_host_name(name)?;
        check_new_host_name(name)?;
        SshTarget::parse(url)?;
        if self.get(name).is_some() {
            return Err(JidrError::usage(format!(
                "a host named '{name}' already exists; remove it first"
            )));
        }
        self.hosts.push(Host {
            name: name.to_owned(),
            url: url.to_owned(),
            added_at: Utc::now(),
        });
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
