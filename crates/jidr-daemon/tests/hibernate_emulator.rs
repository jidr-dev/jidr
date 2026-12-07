//! Phase 13c on a real emulator: hibernate and resume, and the quick-boot
//! save on stop (D42).
#![cfg(feature = "emulator")]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use common::emulator::{Emu, name};
use jidr_sdk::host::process;
use serde_json::{Value, json};

fn adb(info: &Value, args: &[&str]) -> String {
    Command::new(info["adb_path"].as_str().unwrap())
        .args(["-s", info["adb_serial"].as_str().unwrap()])
        .args(args)
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default()
}

/// The activity on top, e.g. `com.android.settings/.Settings`.
fn top_activity(info: &Value) -> String {
    let out = adb(info, &["shell", "dumpsys activity activities"]);
    out.lines()
        .find(|l| l.contains("topResumedActivity") || l.contains("mResumedActivity"))
        .and_then(|l| l.split_whitespace().find(|w| w.contains('/')))
        .unwrap_or_default()
        .trim_end_matches('}')
        .to_string()
}

fn newest_log(dir: &PathBuf) -> String {
    let mut logs: Vec<PathBuf> = std::fs::read_dir(dir)
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .collect();
    logs.sort();
    std::fs::read_to_string(logs.last().unwrap()).unwrap()
}

type Tree = HashMap<u32, (Option<u32>, String)>;

/// Executable file name of a process (`args[0]`, basename only).
fn exe_name(args: &[String]) -> String {
    args.first()
        .and_then(|a| a.rsplit(['/', '\\']).next())
        .unwrap_or("?")
        .to_string()
}

fn ppid_text(ppid: Option<u32>) -> String {
    ppid.map_or("?".to_string(), |p| p.to_string())
}

/// Every process that runs `avd` plus all their descendants: pid -> (ppid, name).
fn emulator_tree(avd: &str) -> Tree {
    let list = process::list();
    let mut pids: Vec<u32> = jidr_backend::testing::emulator_pids(avd)
        .into_iter()
        .flat_map(process::tree)
        .collect();
    pids.sort_unstable();
    pids.dedup();
    pids.into_iter()
        .map(|pid| {
            let info = list.iter().find(|p| p.pid == pid);
            let ppid = info.and_then(|p| p.ppid);
            let name = info.map(|p| exe_name(&p.args)).unwrap_or_default();
            (pid, (ppid, name))
        })
        .collect()
}

/// Prints the emulator's process tree, then watches it from a thread until
/// `finish`: which process exits when, and any new descendants.
struct StopWatch {
    done: Arc<AtomicBool>,
    thread: JoinHandle<()>,
    known: Tree,
}

impl StopWatch {
    fn start(avd: &str) -> Self {
        let known = emulator_tree(avd);
        for (pid, (ppid, name)) in &known {
            println!(
                "stop: tree before: {pid} (ppid {}) {name}",
                ppid_text(*ppid)
            );
        }
        let done = Arc::new(AtomicBool::new(false));
        let thread = {
            let (done, avd, mut seen) = (done.clone(), avd.to_string(), known.clone());
            std::thread::spawn(move || {
                let t = Instant::now();
                let mut exited: Vec<u32> = Vec::new();
                while !done.load(Ordering::Relaxed) {
                    std::thread::sleep(Duration::from_millis(500));
                    let secs = t.elapsed().as_secs_f32();
                    for (pid, (_, name)) in &seen {
                        if !exited.contains(pid) && !process::alive(*pid) {
                            exited.push(*pid);
                            println!("stop: +{secs:.1} s pid {pid} {name} exited");
                        }
                    }
                    for (pid, (ppid, name)) in emulator_tree(&avd) {
                        if let Entry::Vacant(e) = seen.entry(pid) {
                            println!(
                                "stop: +{secs:.1} s new pid {pid} (ppid {}) {name}",
                                ppid_text(ppid)
                            );
                            e.insert((ppid, name));
                        }
                    }
                }
            })
        };
        Self {
            done,
            thread,
            known,
        }
    }

    fn finish(self) {
        self.done.store(true, Ordering::Relaxed);
        let _ = self.thread.join();
        let mut left = 0;
        for (pid, (_, name)) in &self.known {
            if process::alive(*pid) {
                left += 1;
                println!("stop: still alive after stop: {pid} {name}");
            }
        }
        println!("stop: {left} recorded process(es) still alive");
    }
}

/// What the stop left behind: the quick-boot snapshot files, lock entries and
/// the tail of the emulator log.
fn print_after_stop(avd_dir: &Path, logs: &Path) {
    println!("--- default_boot snapshot ---");
    list_dir(&avd_dir.join("snapshots/default_boot"), |_| true);
    println!("--- AVD dir lock entries ---");
    list_dir(avd_dir, |n| n.contains(".lock"));
    println!("--- emulator log at stop ---");
    let mut files: Vec<PathBuf> = std::fs::read_dir(logs)
        .map(|d| d.flatten().map(|e| e.path()).collect())
        .unwrap_or_default();
    files.sort();
    if let Some(f) = files.last() {
        println!("{}", jidr_backend::testing::log_tail(f, 80));
    }
}

fn list_dir(dir: &Path, keep: impl Fn(&str) -> bool) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        println!("{}: unreadable", dir.display());
        return;
    };
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().to_string();
        if !keep(&name) {
            continue;
        }
        let Ok(m) = e.metadata() else { continue };
        let kind = if m.is_dir() { "dir" } else { "file" };
        println!("{name} ({kind}, {} bytes)", m.len());
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn hibernate_resume_and_quick_boot() {
    let h = Emu::start().await;
    let mut c = h.client().await;
    let dev = name("hib");
    let d = h.create(&mut c, &dev, "agent-lean").await;
    let avd = d["avd"].as_str().unwrap().to_string();
    let avd_dir = h.paths.avd_home().join(format!("{avd}.avd"));
    let logs = h.paths.device_logs(&avd);
    let t = Instant::now();
    c.run_long("device.start", json!({ "device": dev })).await;
    println!("cold boot: {:.0} s", t.elapsed().as_secs_f32());

    // An app in the foreground.
    let info = c.ok("device.connect_info", json!({ "device": dev })).await;
    // Right after a first boot the launcher may still take focus back.
    let mut before = String::new();
    for _ in 0..10 {
        adb(
            &info,
            &["shell", "am start -W -n com.android.settings/.Settings"],
        );
        tokio::time::sleep(Duration::from_secs(3)).await;
        before = top_activity(&info);
        if before.contains("settings") {
            break;
        }
    }
    println!("on top before: {before}");
    assert!(
        before.contains("settings"),
        "Settings didn't open: {before:?}"
    );

    // Hibernate, resume, same activity on top.
    let t = Instant::now();
    let d = c
        .run_long("device.hibernate", json!({ "device": dev }))
        .await;
    println!("hibernate: {:.1} s", t.elapsed().as_secs_f32());
    assert_eq!(d["status"]["state"], "hibernated");
    let ram = std::fs::metadata(avd_dir.join("snapshots/jidr-hibernate/ram.bin"))
        .unwrap()
        .len();
    println!("hibernate ram.bin: {} MB", ram / 1_000_000);
    let t = Instant::now();
    c.run_long("device.start", json!({ "device": dev })).await;
    let resumed = t.elapsed().as_secs_f32();
    println!("resume: {resumed:.1} s");
    let info = c.ok("device.connect_info", json!({ "device": dev })).await;
    let after = top_activity(&info);
    println!("on top after: {after}");
    assert_eq!(after, before, "the same activity is on top");
    // Windows: software GPU under WHPX on a 4-vCPU hosted runner; measured 21.1 s.
    let bound = if cfg!(windows) { 30.0 } else { 15.0 };
    println!("resume bound: {bound:.0} s");
    assert!(
        resumed <= bound,
        "resume took {resumed:.1} s (> {bound:.0} s)"
    );

    // Regression: a plain stop saves quick-boot state, and the next start
    // loads it instead of cold booting.
    let watch = StopWatch::start(&avd);
    let t = Instant::now();
    c.ok("device.stop", json!({ "device": dev })).await;
    println!(
        "stop with quick-boot save: {:.1} s",
        t.elapsed().as_secs_f32()
    );
    watch.finish();
    print_after_stop(&avd_dir, &logs);
    let ram = std::fs::metadata(avd_dir.join("snapshots/default_boot/ram.bin"))
        .map(|m| m.len())
        .unwrap_or(0);
    println!("default_boot ram.bin: {} MB", ram / 1_000_000);
    assert!(ram > 0, "the quick-boot save left an empty ram.bin");
    let t = Instant::now();
    c.run_long("device.start", json!({ "device": dev })).await;
    println!("quick boot: {:.1} s", t.elapsed().as_secs_f32());
    let log = newest_log(&logs);
    assert!(
        !log.contains("performing a cold boot"),
        "the start after a stop cold booted:\n{}",
        log.lines()
            .filter(|l| l.contains("napshot"))
            .collect::<Vec<_>>()
            .join("\n")
    );
    c.ok("device.stop", json!({ "device": dev })).await;
    c.ok("device.delete", json!({ "device": dev })).await;
    h.stop().await;
}
