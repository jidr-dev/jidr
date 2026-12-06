//! Device names with a host: `mini/Pixel` (D53, decision 6).
//!
//! A name is remote only when the part before its first `/` is a host in
//! `hosts.json`; any other name stays local, so no existing name changes
//! meaning. `mini:Pixel` is refused because adb serials use `:`, which would
//! otherwise be ambiguous.

use jidr_core::{JidrError, JidrResult};

use crate::hosts::{Host, Hosts};

/// Where a device name points.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Resolved<'a> {
    /// A device on this machine, by the name as given.
    Local(&'a str),
    /// A device on a saved host, with the host prefix removed.
    Remote { host: &'a Host, device: &'a str },
}

impl Hosts {
    /// Resolves `name` against the saved hosts.
    pub fn resolve<'a>(&'a self, name: &'a str) -> JidrResult<Resolved<'a>> {
        if let Some((prefix, device)) = name.split_once('/')
            && let Some(host) = self.get(prefix)
        {
            if device.is_empty() {
                return Err(JidrError::usage(format!(
                    "'{name}' names host '{prefix}' but no device"
                )));
            }
            return Ok(Resolved::Remote { host, device });
        }
        if let Some((prefix, device)) = name.split_once(':')
            && self.get(prefix).is_some()
        {
            return Err(JidrError::usage(format!(
                "'{name}': write {prefix}/{device}, not {prefix}:{device}"
            )));
        }
        Ok(Resolved::Local(name))
    }
}
