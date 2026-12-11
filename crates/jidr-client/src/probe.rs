//! What `jidr remote test` and the app's host list report about a saved host.

use jidr_core::rpc::HostInfo;
use jidr_core::{JidrPaths, JidrResult};
use serde::Serialize;
use serde_json::{Value, json};

use crate::Client;
use crate::hosts::Hosts;

/// One probe of a saved host: who answered and what it runs.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct HostProbe {
    pub host: String,
    /// `ssh` or `tls`: how the host is reached.
    pub transport: &'static str,
    pub version: String,
    pub protocol: String,
    /// The machine the daemon runs on; absent from an older daemon.
    pub server: Option<HostInfo>,
    pub devices: usize,
    pub running: usize,
    /// `host.budget`'s answer; `None` when an older server lacks it.
    pub budget: Option<Value>,
}

/// Connects to the saved host `name` (ssh and `dial`, or TLS; `hello`) as
/// `client_name`, and reads its devices and budget.
pub async fn probe_host(paths: &JidrPaths, name: &str, client_name: &str) -> JidrResult<HostProbe> {
    let transport = Hosts::load(paths)?.get(name).map_or("ssh", |h| {
        if h.url.starts_with("jidr://") {
            "tls"
        } else {
            "ssh"
        }
    });
    let c = Client::connect_host(paths, name, client_name).await?;
    let hello = c.daemon();
    let devices = c.call("device.list", json!({})).await?;
    let list = devices.as_array().map(Vec::as_slice).unwrap_or_default();
    let running = list
        .iter()
        .filter(|d| d["status"]["state"] == "running")
        .count();
    // An older server may lack it; the rest of the report still stands.
    let budget = c.call("host.budget", json!({})).await.ok();
    Ok(HostProbe {
        host: name.to_owned(),
        transport,
        version: hello.version.clone(),
        protocol: hello.protocol.clone(),
        server: hello.host.clone(),
        devices: list.len(),
        running,
        budget,
    })
}
