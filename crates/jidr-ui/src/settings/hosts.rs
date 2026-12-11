//! Settings › Hosts (#140, D53): the saved remote hosts, with their state
//! and last test, and the sheet that adds one (`ssh://` saved as is,
//! `jidr://` paired with a token, D57). `hosts.json` is the CLI's file too:
//! the page reads it again when it opens. Adding a host starts its bridge,
//! removing one stops it and closes its tabs. Probes and pairings run on the
//! bridges' runtime, never on the UI thread; the pairing token is never kept,
//! shown or logged.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;

use jidr_client::hosts::{Host, Hosts, Target};
use jidr_client::probe::{HostProbe, probe_host};
use jidr_core::{ErrorCode, JidrError, JidrResult};
use serde_json::Value;
use slint::{ComponentHandle, ModelRc, VecModel};

use crate::app::Ctx;
use crate::bridge::{Conn, HostKey};
use crate::i18n::{tr, trn};
use crate::model::{self, HostBudget};
use crate::{HostRow, SettingsWindow};

/// The Hosts tab of the Settings window.
pub const TAB: i32 = 3;

/// The `client` a probe names itself in its `hello`, as the bridges do.
const CLIENT: &str = "gui";

/// What the Add sheet's address means.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Address {
    /// `ssh://[user@]host[:port]` (a bare `user@host` gets `ssh://`): saved
    /// with `Hosts::add`.
    Ssh(String),
    /// `jidr://host[:port]`: paired with a token (`pair_host`).
    Jidr(String),
}

impl Address {
    /// Reads what was typed. A bare `user@host` (no `://`) is made
    /// `ssh://user@host`; the URL itself is checked by `jidr-client`, whose
    /// error is returned as is.
    pub fn parse(text: &str) -> JidrResult<Self> {
        let text = text.trim();
        let url = if text.contains("://") {
            text.to_owned()
        } else {
            format!("ssh://{text}")
        };
        Ok(match Target::parse(&url)? {
            Target::Ssh(_) => Self::Ssh(url),
            Target::Tls { .. } => Self::Jidr(url),
        })
    }

    /// The URL saved in `hosts.json`.
    pub fn url(&self) -> &str {
        match self {
            Self::Ssh(u) | Self::Jidr(u) => u,
        }
    }

    /// A `jidr://` host is added by pairing, with the server's token.
    pub fn needs_token(&self) -> bool {
        matches!(self, Self::Jidr(_))
    }
}

/// Whether the Add sheet asks for a pairing token: the address is a
/// `jidr://` one, even half typed.
pub fn wants_token(text: &str) -> bool {
    text.trim_start().starts_with("jidr://")
}

/// A host's last test, while the app runs.
#[derive(Debug, Clone, PartialEq)]
pub enum Probe {
    Testing,
    /// Boxed: a probe is far larger than the other variants.
    Done(Box<HostProbe>),
    /// `jidr-client`'s message and, when there is a known fix, the hint.
    Failed {
        message: String,
        hint: String,
    },
}

impl Probe {
    fn from_result(r: &JidrResult<HostProbe>, url: &str) -> Self {
        match r {
            Ok(p) => Self::Done(Box::new(p.clone())),
            Err(e) => {
                let hint = hint(e, url);
                Self::Failed {
                    message: cause(&e.message, &hint).to_owned(),
                    hint,
                }
            }
        }
    }
}

/// What the page shows: `hosts.json` as last read, or why it couldn't be,
/// and each host's last test.
#[derive(Default)]
struct Page {
    hosts: Vec<Host>,
    error: String,
    probes: BTreeMap<String, Probe>,
}

thread_local! {
    static PAGE: RefCell<Page> = RefCell::default();
}

/// The fix for an error that has one, for the host at `url`: an unknown
/// ssh host key, no `jidr` on the server's `PATH`, a pairing the server
/// revoked. "" for any other error.
pub fn hint(e: &JidrError, url: &str) -> String {
    let detail = |k: &str| {
        e.data
            .as_ref()
            .and_then(|d| d.get(k))
            .and_then(Value::as_str)
    };
    match detail("ssh") {
        Some("host_key") => {
            let cmd = match Target::parse(url) {
                Ok(Target::Ssh(t)) => match t.port {
                    Some(p) => format!("ssh -p {p} {}", t.destination()),
                    None => format!("ssh {}", t.destination()),
                },
                _ => "ssh".to_owned(),
            };
            tr!(
                "Run {} once in a terminal to check and accept the server's key, then test again.",
                cmd
            )
        }
        Some("no_jidr") => tr!(
            "Install jidr on the server and make sure it is on the PATH of a non-interactive ssh session."
        ),
        _ if e.code == ErrorCode::Usage && detail("reason") == Some("not_paired") => tr!(
            "The server no longer trusts this computer: run {} on the server for a new token, then remove this host and add it again.",
            "jidr server pair"
        ),
        _ => String::new(),
    }
}

/// What a row shows of an error's `message`: all of it, or, when the row
/// shows `hint` too, only the cause (`jidr-client`'s messages end in their
/// own fix after a `;`, which the hint says again in the person's language).
pub fn cause<'a>(message: &'a str, hint: &str) -> &'a str {
    if hint.is_empty() {
        return message;
    }
    message.split_once(';').map_or(message, |(cause, _)| cause)
}

/// A successful test in one line: "jidr 0.9.0 · protocol 0.1 · 3 devices,
/// 1 running · 3 of 12 GB in use" (the budget only from a server that has
/// one).
pub fn probe_text(p: &HostProbe) -> String {
    let mut parts = vec![
        tr!("jidr {} · protocol {}", p.version, p.protocol),
        tr!(
            "{}, {}",
            trn!("{n} device", "{n} devices", p.devices),
            tr!("{} running", p.running)
        ),
    ];
    if let Some(b) = p
        .budget
        .as_ref()
        .and_then(|b| serde_json::from_value::<HostBudget>(b.clone()).ok())
    {
        parts.push(tr!(
            "{} of {} GB in use",
            model::gb_number(b.used_mb),
            model::gb_number(b.budget_mb)
        ));
    }
    parts.join(" · ")
}

/// The page's rows: each saved host with its connection's state (from its
/// bridge) and its last test, or the error its bridge stopped on.
pub fn rows(
    hosts: &[Host],
    conn: &BTreeMap<HostKey, Conn>,
    probes: &BTreeMap<String, Probe>,
) -> Vec<HostRow> {
    hosts
        .iter()
        .map(|h| {
            let (state, word, why) =
                model::host_state(false, conn.get(&HostKey::Remote(h.name.clone())));
            let mut row = HostRow {
                name: h.name.clone().into(),
                url: h.url.clone().into(),
                state,
                state_text: word.into(),
                ..HostRow::default()
            };
            match probes.get(&h.name) {
                Some(Probe::Testing) => row.testing = true,
                Some(Probe::Done(p)) => row.probe = probe_text(p).into(),
                Some(Probe::Failed { message, hint }) => {
                    row.probe = message.clone().into();
                    row.probe_failed = true;
                    row.hint = hint.clone().into();
                }
                None if !why.is_empty() => {
                    row.probe = why.into();
                    row.probe_failed = true;
                }
                None => {}
            }
            row
        })
        .collect()
}

/// Reads `hosts.json` again (the CLI may have changed it) and brings the
/// bridges in line: a host it added gets its bridge, one it removed is
/// forgotten. A file that can't be read changes nothing but the page's
/// error line.
pub fn reload(ctx: &Rc<Ctx>) {
    let (hosts, error) = match Hosts::load(&ctx.paths) {
        Ok(h) => (h.list().to_vec(), String::new()),
        Err(e) => (Vec::new(), tr!("Can't read the saved hosts: {}", e.message)),
    };
    if error.is_empty() {
        for h in &hosts {
            if ctx.bridges.get(&HostKey::Remote(h.name.clone())).is_none() {
                crate::app::add_host(ctx, &h.name);
            }
        }
        let gone: Vec<HostKey> = ctx
            .bridges
            .all()
            .iter()
            .map(|b| b.host().clone())
            .filter(|k| matches!(k, HostKey::Remote(n) if !hosts.iter().any(|h| h.name == *n)))
            .collect();
        for k in &gone {
            crate::app::forget_host(ctx, k);
        }
    }
    PAGE.with(|p| {
        let mut p = p.borrow_mut();
        p.probes
            .retain(|name, _| hosts.iter().any(|h| h.name == *name));
        p.hosts = hosts;
        p.error = error;
    });
}

/// Puts the page's rows and error into `win`.
pub fn fill(win: &SettingsWindow, ctx: &Ctx) {
    let st = ctx.state.borrow();
    PAGE.with(|p| {
        let p = p.borrow();
        win.set_hosts(ModelRc::new(VecModel::from(rows(
            &p.hosts, &st.conn, &p.probes,
        ))));
        win.set_hosts_error(p.error.clone().into());
    });
}

/// Refreshes the Hosts page of every Settings window (a host's state or
/// test changed).
pub fn refresh_open(ctx: &Ctx) {
    for w in ctx.windows.borrow().iter() {
        if let Some(w) = w.downcast_ref::<SettingsWindow>() {
            fill(w, ctx);
        }
    }
}

/// Tests the saved host `name` (connect, `hello`, `device.list`,
/// `host.budget`) off the UI thread and shows the answer in its row. A host
/// whose bridge waits (unreachable, or needing attention) and that now
/// answers is tried again at once.
pub fn test(ctx: &Rc<Ctx>, name: &str) {
    let url = PAGE.with(|p| {
        let mut p = p.borrow_mut();
        p.probes.insert(name.to_owned(), Probe::Testing);
        p.hosts
            .iter()
            .find(|h| h.name == name)
            .map(|h| h.url.clone())
            .unwrap_or_default()
    });
    refresh_open(ctx);
    let host = name.to_owned();
    let token = crate::app::defer(move |r: JidrResult<HostProbe>| {
        let probe = Probe::from_result(&r, &url);
        PAGE.with(|p| {
            let mut p = p.borrow_mut();
            // Removed while it was tested: nothing to show.
            if p.probes.contains_key(&host) {
                p.probes.insert(host.clone(), probe);
            }
        });
        let Some(c) = crate::app::ctx() else { return };
        let key = HostKey::Remote(host);
        let waiting = !matches!(c.state.borrow().conn.get(&key), Some(Conn::Online));
        if r.is_ok()
            && waiting
            && let Some(b) = c.bridges.get(&key)
        {
            b.retry();
        }
        refresh_open(&c);
    });
    let (paths, name) = (ctx.paths.clone(), name.to_owned());
    ctx.bridges.handle().spawn(async move {
        crate::app::fire(token, probe_host(&paths, &name, CLIENT).await);
    });
}

/// A host was saved: close the sheet, start its bridge and test it.
fn added(ctx: &Rc<Ctx>, win: &SettingsWindow, name: &str) {
    win.set_add_open(false);
    win.set_add_busy(false);
    win.set_add_name("".into());
    win.set_add_address("".into());
    win.set_add_token("".into());
    win.set_add_error("".into());
    win.set_add_hint("".into());
    started(ctx, name);
}

/// A host was saved: start its bridge and test it (with or without the
/// Settings window).
fn started(ctx: &Rc<Ctx>, name: &str) {
    reload(ctx);
    crate::app::add_host(ctx, name);
    test(ctx, name);
}

/// The Add sheet's button: an `ssh://` host is saved at once; a `jidr://`
/// one is paired off the UI thread first (nothing is saved if that fails).
/// `jidr-client` checks the name (its rules and reserved names) and the URL;
/// its error shows in the sheet.
pub fn add(
    ctx: &Rc<Ctx>,
    weak: &slint::Weak<SettingsWindow>,
    name: &str,
    address: &str,
    token: &str,
) {
    let Some(win) = weak.upgrade() else { return };
    let name = name.trim().to_owned();
    let failed = |win: &SettingsWindow, e: &JidrError, url: &str| {
        let hint = hint(e, url);
        win.set_add_busy(false);
        win.set_add_error(cause(&e.message, &hint).into());
        win.set_add_hint(hint.into());
    };
    let address = match Address::parse(address) {
        Ok(a) => a,
        Err(e) => return failed(&win, &e, ""),
    };
    if !address.needs_token() {
        let saved = Hosts::load(&ctx.paths).and_then(|mut hosts| {
            hosts.add(&name, address.url())?;
            hosts.save(&ctx.paths)
        });
        return match saved {
            Ok(()) => added(ctx, &win, &name),
            Err(e) => failed(&win, &e, address.url()),
        };
    }
    // The token leaves the window now; only the pairing holds it.
    win.set_add_token("".into());
    win.set_add_busy(true);
    win.set_add_error("".into());
    win.set_add_hint("".into());
    let url = address.url().to_owned();
    let (w, n, u) = (weak.clone(), name.clone(), url.clone());
    let done = crate::app::defer(move |r: JidrResult<()>| {
        let Some(c) = crate::app::ctx() else { return };
        match (r, w.upgrade()) {
            (Ok(()), Some(win)) => added(&c, &win, &n),
            // Settings closed meanwhile: the host is saved all the same.
            (Ok(()), None) => started(&c, &n),
            (Err(e), Some(win)) => failed(&win, &e, &u),
            (Err(_), None) => {}
        }
    });
    let (paths, token) = (ctx.paths.clone(), token.trim().to_owned());
    ctx.bridges.handle().spawn(async move {
        let r = jidr_client::pair_host(&paths, &name, &url, &token, None)
            .await
            .map(drop);
        crate::app::fire(done, r);
    });
}

/// Removes the saved host `name` (the Remove dialog said yes): out of
/// `hosts.json`, its bridge stopped, its section and tabs gone. A host the
/// CLI already removed is forgotten all the same.
pub fn remove(ctx: &Rc<Ctx>, name: &str) {
    let removed = Hosts::load(&ctx.paths).and_then(|mut hosts| match hosts.remove(name) {
        Ok(_) => hosts.save(&ctx.paths),
        Err(e) if e.code == ErrorCode::NotFound => Ok(()),
        Err(e) => Err(e),
    });
    if let Err(e) = removed {
        crate::app::toast(
            &ctx.app.as_weak(),
            tr!("Couldn't remove the host: {}", e.message),
        );
        return;
    }
    PAGE.with(|p| p.borrow_mut().probes.remove(name));
    crate::app::forget_host(ctx, &HostKey::Remote(name.to_owned()));
    reload(ctx);
    refresh_open(ctx);
}

/// Wires the Hosts page of `win` and fills it from `hosts.json`.
pub fn wire(win: &SettingsWindow, ctx: &Rc<Ctx>) {
    reload(ctx);
    fill(win, ctx);
    win.on_needs_token(|text| wants_token(&text));
    let c = ctx.clone();
    let w = win.as_weak();
    win.on_hosts_opened(move || {
        reload(&c);
        if let Some(win) = w.upgrade() {
            fill(&win, &c);
        }
    });
    let c = ctx.clone();
    let w = win.as_weak();
    win.on_add_host(move |name, address, token| add(&c, &w, &name, &address, &token));
    let c = ctx.clone();
    win.on_test_host(move |name| test(&c, &name));
    let c = ctx.clone();
    win.on_remove_host(move |name| remove(&c, &name));
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;
    use serde_json::json;
    use slint::Model;

    #[test]
    fn a_bare_user_at_host_is_made_ssh() {
        let a = Address::parse("  me@mini.local ").unwrap();
        assert_eq!(a, Address::Ssh("ssh://me@mini.local".into()));
        assert!(!a.needs_token());
        assert_eq!(
            Address::parse("me@mini.local:2222").unwrap().url(),
            "ssh://me@mini.local:2222"
        );
    }

    #[test]
    fn an_ssh_url_is_kept_as_typed() {
        let a = Address::parse("ssh://me@mini.local:22").unwrap();
        assert_eq!(a, Address::Ssh("ssh://me@mini.local:22".into()));
        assert!(!a.needs_token());
    }

    #[test]
    fn a_jidr_url_needs_a_token() {
        let a = Address::parse("jidr://mini.local:7444").unwrap();
        assert_eq!(a, Address::Jidr("jidr://mini.local:7444".into()));
        assert!(a.needs_token());
        // The sheet asks for the token as soon as the scheme is typed.
        assert!(wants_token("jidr://"));
        assert!(!wants_token("me@mini.local"));
    }

    #[test]
    fn a_bad_address_shows_the_clients_error() {
        let e = Address::parse("http://mini.local").unwrap_err();
        assert_eq!(e.code, ErrorCode::Usage);
        assert!(e.message.contains("ssh:// or jidr://"), "{}", e.message);
        assert!(Address::parse("").is_err());
        assert!(Address::parse("me@-oProxyCommand=x").is_err());
        assert!(Address::parse("jidr://mini.local:0").is_err());
    }

    #[test]
    fn errors_with_a_fix_get_their_hint() {
        let key = JidrError::unexpected("ssh does not trust the host key")
            .with_data(json!({ "ssh": "host_key", "host": "mini" }));
        assert_eq!(
            hint(&key, "ssh://me@mini.local:2222"),
            "Run ssh -p 2222 me@mini.local once in a terminal to check and accept the server's key, then test again."
        );
        assert!(hint(&key, "ssh://mini.local").contains("ssh mini.local once"));
        let no_jidr = JidrError::unexpected("jidr is not installed")
            .with_data(json!({ "ssh": "no_jidr", "host": "mini" }));
        assert!(hint(&no_jidr, "ssh://mini.local").contains("PATH"));
        let unpaired = JidrError::usage("not paired").with_data(json!({ "reason": "not_paired" }));
        assert!(hint(&unpaired, "jidr://mini.local").contains("jidr server pair"));
        let other =
            JidrError::unexpected("cannot reach").with_data(json!({ "ssh": "unreachable" }));
        assert_eq!(hint(&other, "ssh://mini.local"), "");
    }

    /// Code review P3-6: a row with a hint doesn't repeat the client's own
    /// fix after the cause.
    #[test]
    fn a_hint_replaces_the_fix_in_the_message() {
        let key = JidrError::unexpected(
            "ssh does not trust the host key of 'lab'; run `ssh ci@lab` once in a terminal to check and accept it",
        )
        .with_data(json!({ "ssh": "host_key", "host": "lab" }));
        let Probe::Failed { message, hint } = Probe::from_result(&Err(key), "ssh://ci@lab") else {
            panic!("a failed test");
        };
        assert_eq!(message, "ssh does not trust the host key of 'lab'");
        assert!(hint.contains("ssh ci@lab once"), "{hint}");
        // No hint: the whole message.
        assert_eq!(
            cause("cannot reach 'a'; refused", ""),
            "cannot reach 'a'; refused"
        );
        assert_eq!(cause("no fix after it", "a hint"), "no fix after it");
    }

    fn probe(budget: Option<Value>) -> HostProbe {
        HostProbe {
            host: "mini".into(),
            transport: "ssh",
            version: "0.9.0".into(),
            protocol: "0.1".into(),
            server: None,
            devices: 3,
            running: 1,
            budget,
        }
    }

    #[test]
    fn a_probe_reads_as_one_line() {
        let b = json!({ "budget_mb": 12 * 1024, "used_mb": 3 * 1024, "devices": [] });
        assert_eq!(
            probe_text(&probe(Some(b))),
            "jidr 0.9.0 · protocol 0.1 · 3 devices, 1 running · 3 of 12 GB in use"
        );
        assert_eq!(
            probe_text(&probe(None)),
            "jidr 0.9.0 · protocol 0.1 · 3 devices, 1 running"
        );
    }

    fn host(name: &str, url: &str) -> Host {
        Host {
            name: name.into(),
            url: url.into(),
            added_at: Utc::now(),
            pin: None,
        }
    }

    #[test]
    fn rows_show_state_test_and_attention() {
        let hosts = [
            host("attic", "ssh://me@attic.local"),
            host("mini", "ssh://me@mini.local"),
            host("lab", "ssh://lab"),
        ];
        let mut conn = BTreeMap::new();
        conn.insert(HostKey::Remote("mini".into()), Conn::Online);
        conn.insert(
            HostKey::Remote("lab".into()),
            Conn::NeedsAttention("ssh does not trust the host key".into()),
        );
        let mut probes = BTreeMap::new();
        probes.insert("mini".to_owned(), Probe::Done(Box::new(probe(None))));
        probes.insert("attic".to_owned(), Probe::Testing);
        let r = rows(&hosts, &conn, &probes);
        assert_eq!(r.len(), 3);
        assert_eq!(r[0].name, "attic");
        assert!(r[0].testing);
        assert_eq!(r[0].state, crate::ConnState::Connecting);
        assert_eq!(r[1].state_text, "connected");
        assert!(r[1].probe.starts_with("jidr 0.9.0"));
        assert!(!r[1].probe_failed);
        assert_eq!(r[2].state, crate::ConnState::NeedsAttention);
        assert_eq!(r[2].probe, "ssh does not trust the host key");
        assert!(r[2].probe_failed);
    }

    /// A port nothing listens on (reserved, then let go).
    fn free_port() -> u16 {
        std::net::TcpListener::bind("127.0.0.1:0")
            .and_then(|l| l.local_addr())
            .map(|a| a.port())
            .unwrap()
    }

    /// Settings opens on Hosts and lists the two hosts of a `hosts.json`
    /// written beforehand (by the CLI, say), each getting its bridge; once
    /// the CLI removes one, opening the tab again forgets it.
    #[test]
    fn the_hosts_tab_lists_the_saved_hosts() {
        crate::offscreen::init().unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let paths = jidr_core::JidrPaths::under(tmp.path());
        // Paired TLS hosts on loopback: their bridges only try 127.0.0.1
        // (refused), never `ssh` or the network.
        let pin = format!("sha256:{}", "ab".repeat(32));
        let file = json!({ "hosts": [
            { "name": "mini", "url": format!("jidr://127.0.0.1:{}", free_port()),
              "added_at": "2026-12-01T10:00:00Z", "pin": pin },
            { "name": "attic", "url": format!("jidr://127.0.0.1:{}", free_port()),
              "added_at": "2026-12-02T10:00:00Z", "pin": pin },
        ]});
        std::fs::create_dir_all(&paths.data).unwrap();
        std::fs::write(paths.hosts_file(), file.to_string()).unwrap();

        let app = crate::AppWindow::new().unwrap();
        let ctx = Rc::new(Ctx {
            app: app.clone_strong(),
            bridges: crate::bridge::Bridges::new(paths.clone(), |_| {}).unwrap(),
            state: crate::app::state(),
            prefs: RefCell::default(),
            paths,
            windows: RefCell::default(),
            catalog: RefCell::default(),
            pending_confirm: RefCell::default(),
            player: RefCell::default(),
            pending_exhausted: RefCell::default(),
        });
        crate::settings::open(&ctx, TAB);
        let win = ctx
            .windows
            .borrow()
            .iter()
            .find_map(|w| w.downcast_ref::<SettingsWindow>().map(|w| w.clone_strong()))
            .unwrap();
        assert_eq!(win.get_tab(), TAB);
        let rows: Vec<HostRow> = win.get_hosts().iter().collect();
        let names: Vec<&str> = rows.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(names, ["mini", "attic"], "in the order they were added");
        assert!(rows[0].url.starts_with("jidr://127.0.0.1:"));
        assert_eq!(win.get_hosts_error(), "");
        // Each listed host has its bridge and a sidebar section.
        assert_eq!(ctx.bridges.all().len(), 3);
        assert!(ctx.state.borrow().grouped());
        crate::offscreen::render(win.window(), 820, 700).unwrap();

        let mut hosts = Hosts::load(&ctx.paths).unwrap();
        hosts.remove("attic").unwrap();
        hosts.save(&ctx.paths).unwrap();
        win.invoke_hosts_opened();
        let names: Vec<String> = win.get_hosts().iter().map(|r| r.name.to_string()).collect();
        assert_eq!(names, ["mini"]);
        let attic = HostKey::Remote("attic".into());
        assert!(ctx.bridges.get(&attic).is_none());
        assert!(!ctx.state.borrow().conn.contains_key(&attic));
    }
}
