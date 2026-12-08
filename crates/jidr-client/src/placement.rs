//! Placement across hosts (D58): which host should take a new device.
//!
//! [`probe`] asks one host for its free RAM budget and what the wanted device
//! would cost there; [`rank`] orders the probed hosts. Both are pure data in,
//! data out, so MCP (and later the CLI) share one rule.

use jidr_core::JidrError;
use serde::Serialize;
use serde_json::{Value, json};

use crate::Client;

/// Expected cost of a slim simulator (D51). Mirrors `SIM_SLIM_EXPECTED_MB` in
/// `jidr-daemon`'s `simulator.rs`; the daemon's value wins if they ever differ.
pub const SIM_SLIM_EXPECTED_MB: u64 = 1024;
/// Expected cost of a stock simulator (D51), the counterpart of the daemon's
/// stock figure.
pub const SIM_STOCK_EXPECTED_MB: u64 = 4096;

/// What is being placed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Want {
    /// A device cloned from a base, by the base's name or id.
    Pool { base: String },
    /// An iOS simulator lease.
    Simulator { slim: bool },
}

/// One host's answer to [`probe`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Candidate {
    /// `None` is this machine.
    pub host: Option<String>,
    /// The budget minus what running devices use, in MB.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub free_mb: Option<u64>,
    /// What the device is expected to cost there; `None` when the host can't
    /// say (a server older than D58).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub need_mb: Option<u64>,
    /// Why the host can't take it: `unreachable`, `no_base`, `not_macos`,
    /// `no_simulator_lease`, or the error code of the failed call.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub skipped: Option<String>,
}

/// The need of `want` on a host, or why the host is skipped. `os` is the
/// host's operating system, `commands` the ids from its `commands.list` and
/// `bases` its `base.list` result (only read for a pool request).
pub fn eligible(
    want: &Want,
    os: Option<&str>,
    commands: &[String],
    bases: &Value,
) -> Result<Option<u64>, String> {
    match want {
        Want::Pool { base } => {
            let entry = bases
                .as_array()
                .and_then(|l| l.iter().find(|b| b["name"] == *base || b["id"] == *base))
                .ok_or_else(|| "no_base".to_owned())?;
            Ok(entry["expected_mb"].as_u64())
        }
        Want::Simulator { slim } => {
            if os != Some("macos") {
                return Err("not_macos".to_owned());
            }
            if !commands.iter().any(|c| c == "simulator.lease") {
                return Err("no_simulator_lease".to_owned());
            }
            Ok(Some(if *slim {
                SIM_SLIM_EXPECTED_MB
            } else {
                SIM_STOCK_EXPECTED_MB
            }))
        }
    }
}

/// Asks the host `client` is connected to whether it can take `want`. `host`
/// is its name (`None`: this machine). A failed call is recorded in
/// `skipped`, never returned as an error.
pub async fn probe(client: &Client, host: Option<&str>, want: &Want) -> Candidate {
    let mut cand = Candidate {
        host: host.map(str::to_owned),
        free_mb: None,
        need_mb: None,
        skipped: None,
    };
    if let Err(why) = probe_into(client, host, want, &mut cand).await {
        cand.skipped = Some(why);
    }
    cand
}

async fn probe_into(
    client: &Client,
    host: Option<&str>,
    want: &Want,
    cand: &mut Candidate,
) -> Result<(), String> {
    let code = |e: JidrError| e.code.to_string();
    let budget = client.call("host.budget", json!({})).await.map_err(code)?;
    cand.free_mb = Some(
        budget["budget_mb"]
            .as_u64()
            .unwrap_or(0)
            .saturating_sub(budget["used_mb"].as_u64().unwrap_or(0)),
    );
    let (commands, bases) = match want {
        Want::Pool { .. } => (
            Vec::new(),
            client.call("base.list", json!({})).await.map_err(code)?,
        ),
        Want::Simulator { .. } => {
            let list = client
                .call("commands.list", json!({}))
                .await
                .map_err(code)?;
            let ids = list
                .as_array()
                .map(|l| {
                    l.iter()
                        .filter_map(|c| c["id"].as_str().map(str::to_owned))
                        .collect()
                })
                .unwrap_or_default();
            (ids, Value::Null)
        }
    };
    // A local daemon's `hello` may lack `host`: it runs on this machine.
    let os = match (&client.daemon().host, host) {
        (Some(h), _) => Some(h.os.as_str()),
        (None, None) => Some(std::env::consts::OS),
        (None, Some(_)) => None,
    };
    cand.need_mb = eligible(want, os, &commands, &bases)?;
    Ok(())
}

/// The indexes of the eligible candidates (`skipped` is `None`), best first:
///
/// 1. a known need that fits (`need_mb <= free_mb`), most free room first;
/// 2. an unknown need (an older server), most free room first;
/// 3. a known need that doesn't fit, most free room first.
///
/// Ties go to this machine (`host: None`), then to the lower host name.
pub fn rank(cands: &[Candidate]) -> Vec<usize> {
    let group = |c: &Candidate| match c.need_mb {
        Some(need) if need <= c.free_mb.unwrap_or(0) => 0,
        None => 1,
        Some(_) => 2,
    };
    let mut idx: Vec<usize> = (0..cands.len())
        .filter(|&i| cands[i].skipped.is_none())
        .collect();
    idx.sort_by(|&a, &b| {
        let (ca, cb) = (&cands[a], &cands[b]);
        group(ca)
            .cmp(&group(cb))
            .then(cb.free_mb.cmp(&ca.free_mb))
            .then(ca.host.cmp(&cb.host))
    });
    idx
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cand(host: Option<&str>, free: u64, need: Option<u64>) -> Candidate {
        Candidate {
            host: host.map(str::to_owned),
            free_mb: Some(free),
            need_mb: need,
            skipped: None,
        }
    }

    fn pool(base: &str) -> Want {
        Want::Pool {
            base: base.to_owned(),
        }
    }

    #[test]
    fn rank_prefers_the_most_free_room_among_fits() {
        let c = [
            cand(Some("a"), 8000, Some(4096)),
            cand(Some("b"), 12000, Some(4096)),
        ];
        assert_eq!(rank(&c), [1, 0]);
    }

    #[test]
    fn rank_breaks_ties_for_this_machine_then_by_name() {
        let c = [
            cand(Some("b"), 8000, Some(4096)),
            cand(Some("a"), 8000, Some(4096)),
            cand(None, 8000, Some(4096)),
        ];
        assert_eq!(rank(&c), [2, 1, 0]);
    }

    #[test]
    fn rank_puts_a_fitting_host_before_one_that_does_not_fit() {
        let c = [
            cand(Some("big"), 2000, Some(4096)),
            cand(Some("small"), 5000, Some(4096)),
        ];
        assert_eq!(rank(&c), [1, 0]);
        let c = [
            cand(Some("less"), 500, Some(4096)),
            cand(Some("tight"), 1000, Some(4096)),
        ];
        assert_eq!(rank(&c), [1, 0], "none fits: most free room first");
    }

    #[test]
    fn rank_puts_an_unknown_need_after_known_fits_and_before_misfits() {
        let c = [
            cand(Some("old"), 20000, None),
            cand(Some("misfit"), 3000, Some(4096)),
            cand(Some("fits"), 5000, Some(4096)),
        ];
        assert_eq!(rank(&c), [2, 0, 1]);
    }

    #[test]
    fn rank_leaves_out_skipped_hosts() {
        let mut skipped = cand(Some("down"), 99999, Some(1));
        skipped.skipped = Some("unreachable".to_owned());
        assert_eq!(rank(&[skipped.clone(), cand(None, 1, Some(1))]), [1]);
        assert!(rank(&[skipped]).is_empty());
        assert!(rank(&[]).is_empty());
    }

    #[test]
    fn eligible_finds_a_base_by_name_and_by_id() {
        let bases = json!([{ "id": "b-1", "name": "Base", "expected_mb": 4096 }]);
        assert_eq!(eligible(&pool("Base"), None, &[], &bases), Ok(Some(4096)));
        assert_eq!(eligible(&pool("b-1"), None, &[], &bases), Ok(Some(4096)));
    }

    #[test]
    fn eligible_skips_a_missing_base() {
        let bases = json!([{ "id": "b-1", "name": "Base", "expected_mb": 4096 }]);
        assert_eq!(
            eligible(&pool("other"), None, &[], &bases),
            Err("no_base".to_owned())
        );
        assert_eq!(
            eligible(&pool("Base"), None, &[], &json!([])),
            Err("no_base".to_owned())
        );
    }

    #[test]
    fn eligible_reads_an_older_server_as_an_unknown_need() {
        let bases = json!([{ "id": "b-1", "name": "Base" }]);
        assert_eq!(eligible(&pool("Base"), None, &[], &bases), Ok(None));
    }

    #[test]
    fn eligible_simulator_needs_macos_and_the_lease_command() {
        let lease = vec!["simulator.lease".to_owned()];
        let none = Value::Null;
        let slim = Want::Simulator { slim: true };
        let stock = Want::Simulator { slim: false };
        assert_eq!(
            eligible(&slim, Some("linux"), &lease, &none),
            Err("not_macos".to_owned())
        );
        assert_eq!(
            eligible(&slim, None, &lease, &none),
            Err("not_macos".to_owned())
        );
        assert_eq!(
            eligible(&slim, Some("macos"), &[], &none),
            Err("no_simulator_lease".to_owned())
        );
        assert_eq!(
            eligible(&slim, Some("macos"), &lease, &none),
            Ok(Some(1024))
        );
        assert_eq!(
            eligible(&stock, Some("macos"), &lease, &none),
            Ok(Some(4096))
        );
    }
}
