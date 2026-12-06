//! `jidr-fake-tool`: a stand-in for `adb`, `emulator`, `simctl` and the other
//! tools Jidr runs, for tests on every OS (Windows has no `sh`, #50).
//!
//! Copied as `<dir>/<name>[.exe]` (see `jidr_testkit::install_fake`), it
//! reads `<dir>/<name>.fake.json`, an ordered list of rules
//! ([`rules::Rule`]), and acts out the first one that matches its
//! arguments. Run under its own name it has one command: `reap <list-file>`
//! ([`reap`]).

mod bridge;
mod reap;
mod rules;
mod serve;

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{Duration, Instant};

use rules::Rule;

const OWN_NAME: &str = "jidr-fake-tool";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let result = std::env::current_exe()
        .map_err(|e| format!("finding myself: {e}"))
        .and_then(|exe| run(&exe, &args));
    match result {
        Ok(code) => ExitCode::from(u8::try_from(code & 0xff).unwrap_or(1)),
        Err(e) => {
            eprintln!("{OWN_NAME}: {e}");
            ExitCode::from(127)
        }
    }
}

/// The tool's name: its file name without the platform's executable suffix.
fn tool_name(exe: &Path) -> String {
    let file = exe
        .file_name()
        .map(|f| f.to_string_lossy().into_owned())
        .unwrap_or_default();
    match file.strip_suffix(std::env::consts::EXE_SUFFIX) {
        Some(stem) if !std::env::consts::EXE_SUFFIX.is_empty() => stem.to_string(),
        _ => file,
    }
}

fn run(exe: &Path, args: &[String]) -> Result<i32, String> {
    let name = tool_name(exe);
    if name == OWN_NAME {
        return match args {
            [cmd, list] if cmd == "reap" => reap::run(Path::new(list)).map(|()| 0),
            _ => Err(format!("usage: {OWN_NAME} reap <list-file>")),
        };
    }
    let dir = exe.parent().map(Path::to_path_buf).unwrap_or_default();
    let file = dir.join(format!("{name}.fake.json"));
    let text = std::fs::read_to_string(&file).map_err(|e| format!("{}: {e}", file.display()))?;
    let rules = rules::parse(&text, &dir).map_err(|e| format!("{}: {e}", file.display()))?;
    let rule = rules
        .iter()
        .find(|r| r.matches(args))
        .ok_or_else(|| format!("{name}: no rule matches `{}`", args.join(" ")))?;
    act(rule, args)
}

fn act(rule: &Rule, args: &[String]) -> Result<i32, String> {
    if let Some(log) = &rule.log_args_to {
        append_line(log, &args.join(" "))?;
    }
    if let Some(addr) = &rule.serve {
        return serve::call(addr, args);
    }
    if let Some(path) = &rule.wait_for {
        let deadline = Instant::now() + Duration::from_millis(rule.wait_ms);
        while !path.exists() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    if let Some(path) = &rule.touch {
        touch(path)?;
    }
    let env = |k: &str| std::env::var(k).ok();
    if let Some(text) = &rule.stdout {
        let mut out = std::io::stdout();
        let _ = out.write_all(rules::expand(text, env).as_bytes());
        let _ = out.flush();
    }
    if let Some(text) = &rule.stderr {
        let mut err = std::io::stderr();
        let _ = err.write_all(rules::expand(text, env).as_bytes());
        let _ = err.flush();
    }
    if let Some(socket) = &rule.bridge {
        return bridge::bridge(rule, socket);
    }
    if let Some(program) = &rule.exec {
        return bridge::exec(program, &rule.exec_args, &rule.exec_env);
    }
    if rule.sleep_ms > 0 {
        std::thread::sleep(Duration::from_millis(rule.sleep_ms));
    }
    Ok(rule.exit)
}

fn append_line(path: &PathBuf, line: &str) -> Result<(), String> {
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    writeln!(f, "{line}").map_err(|e| format!("{}: {e}", path.display()))
}

fn touch(path: &Path) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
    }
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .map(drop)
        .map_err(|e| format!("{}: {e}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_name_drops_the_exe_suffix() {
        let exe = format!("adb{}", std::env::consts::EXE_SUFFIX);
        assert_eq!(tool_name(&Path::new("/x").join(exe)), "adb");
        assert_eq!(tool_name(Path::new("/x/simctl")), "simctl");
    }

    #[test]
    fn acts_out_the_first_matching_rule() {
        let dir = std::env::temp_dir().join(format!("jidr-fake-act-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("adb.fake.json"),
            r#"[
              {"args": ["reconnect"], "skip_serial": true, "touch": "sub/flag", "log_args_to": "calls"},
              {"args": ["shell"], "skip_serial": true, "if_exists": "sub/flag", "stdout": "ok\n"},
              {"args": ["shell"], "skip_serial": true, "exit": 1, "stderr": "offline\n"},
              {"exit": 7}
            ]"#,
        )
        .unwrap();
        let exe = dir.join("adb");
        let a = |s: &[&str]| s.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        assert_eq!(run(&exe, &a(&["-s", "e-1", "shell", "id"])).unwrap(), 1);
        assert_eq!(run(&exe, &a(&["-s", "e-1", "reconnect"])).unwrap(), 0);
        assert!(dir.join("sub/flag").exists());
        assert_eq!(
            std::fs::read_to_string(dir.join("calls")).unwrap(),
            "-s e-1 reconnect\n"
        );
        assert_eq!(run(&exe, &a(&["-s", "e-1", "shell", "id"])).unwrap(), 0);
        assert_eq!(run(&exe, &a(&["devices"])).unwrap(), 7);
        let e = run(&dir.join("emulator"), &[]).unwrap_err();
        assert!(e.contains("emulator.fake.json"), "{e}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
