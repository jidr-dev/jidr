//! The desktop glue that differs by OS: file pickers, the clipboard, opening
//! URLs and folders, a terminal, and the system's appearance.
//!
//! macOS keeps its native tools (`osascript`, `pbcopy`, `pbpaste`, `open`,
//! `defaults`). Linux (#50, D55) uses `rfd` (the XDG desktop portal),
//! `arboard` (X11 and Wayland), the `open` crate (`xdg-open`), a terminal
//! emulator from `$TERMINAL` or the usual names, and GNOME's or KDE's
//! settings for dark mode and reduced motion.

use std::path::{Path, PathBuf};

/// Which files a picker offers.
#[derive(Debug, Clone, Copy, Default)]
pub struct Filter<'a> {
    /// What the files are, shown by the Linux picker.
    pub name: &'a str,
    /// Extensions without dots; empty takes any file.
    pub extensions: &'a [&'a str],
    /// macOS also offers these uniform type identifiers.
    pub mac_types: &'a [&'a str],
}

/// Asks for one file.
pub fn choose_file(prompt: &str, filter: Filter<'_>) -> Option<PathBuf> {
    imp::choose_file(prompt, filter)
}

/// Asks for one folder.
pub fn choose_folder(prompt: &str) -> Option<PathBuf> {
    imp::choose_folder(prompt)
}

/// Asks where to save a file, suggesting `name`.
pub fn save_file(prompt: &str, name: &str) -> Option<PathBuf> {
    imp::save_file(prompt, name)
}

/// Asks for a line of text. `Err` says why no dialog could be shown.
pub fn ask_text(prompt: &str, default: &str) -> Result<Option<String>, String> {
    imp::ask_text(prompt, default)
}

/// Puts `text` on the clipboard.
pub fn copy_text(text: &str) {
    imp::copy_text(text);
}

/// Puts the PNG at `path` on the clipboard as an image.
pub fn copy_png(path: &str) {
    if !path.is_empty() {
        imp::copy_png(path);
    }
}

/// The clipboard's text, if any. Blocking: call it off the UI thread.
pub fn paste_text() -> Option<String> {
    imp::paste_text()
}

/// Opens a URL in the browser.
pub fn open_url(url: &str) {
    imp::open_url(url);
}

/// Shows `path` in the file manager (macOS selects it in Finder; Linux
/// opens its folder).
pub fn reveal(path: &Path) {
    imp::reveal(path);
}

/// Runs `cmd` (a POSIX shell command line) in a new terminal window.
pub fn run_in_terminal(cmd: &str) -> bool {
    imp::run_in_terminal(cmd)
}

/// The system is in dark mode (true when it can't tell).
pub fn system_dark() -> bool {
    imp::system_dark()
}

/// The system asks for reduced motion.
pub fn system_reduce_motion() -> bool {
    imp::system_reduce_motion()
}

/// `osascript` arguments that put the PNG at `path` on the pasteboard.
/// The path goes in as `argv`, never into the script text, so no file
/// name can change what the script does.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn copy_png_args(path: &str) -> [&str; 7] {
    [
        "-e",
        "on run argv",
        "-e",
        "set the clipboard to (read (POSIX file (item 1 of argv)) as «class PNGf»)",
        "-e",
        "end run",
        path,
    ]
}

#[cfg(target_os = "macos")]
mod imp {
    use std::path::{Path, PathBuf};

    fn osascript(lines: &[&str], args: &[&str]) -> Option<String> {
        let mut cmd = std::process::Command::new("osascript");
        for l in lines {
            cmd.args(["-e", l]);
        }
        let out = cmd.args(args).output().ok()?;
        let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
        (out.status.success() && !s.is_empty()).then_some(s)
    }

    pub fn choose_file(prompt: &str, filter: super::Filter<'_>) -> Option<PathBuf> {
        let of_type = if filter.extensions.is_empty() {
            String::new()
        } else {
            let types: Vec<String> = filter
                .extensions
                .iter()
                .chain(filter.mac_types)
                .map(|e| crate::i18n::applescript_string(e))
                .collect();
            format!(" of type {{{}}}", types.join(", "))
        };
        osascript(
            &[
                "on run argv",
                &format!("POSIX path of (choose file with prompt (item 1 of argv){of_type})"),
                "end run",
            ],
            &[prompt],
        )
        .map(PathBuf::from)
    }

    pub fn choose_folder(prompt: &str) -> Option<PathBuf> {
        osascript(
            &[
                "on run argv",
                "POSIX path of (choose folder with prompt (item 1 of argv))",
                "end run",
            ],
            &[prompt],
        )
        .map(PathBuf::from)
    }

    pub fn save_file(prompt: &str, name: &str) -> Option<PathBuf> {
        osascript(
            &[
                "on run argv",
                "POSIX path of (choose file name with prompt (item 1 of argv) default name (item 2 of argv))",
                "end run",
            ],
            &[prompt, name],
        )
        .map(PathBuf::from)
    }

    pub fn ask_text(prompt: &str, default: &str) -> Result<Option<String>, String> {
        Ok(osascript(
            &[
                "on run argv",
                "text returned of (display dialog (item 1 of argv) default answer (item 2 of argv))",
                "end run",
            ],
            &[prompt, default],
        ))
    }

    pub fn copy_text(text: &str) {
        use std::io::Write as _;
        if let Ok(mut child) = std::process::Command::new("pbcopy")
            .stdin(std::process::Stdio::piped())
            .spawn()
        {
            if let Some(stdin) = child.stdin.as_mut() {
                let _ = stdin.write_all(text.as_bytes());
            }
            let _ = child.wait();
        }
    }

    pub fn copy_png(path: &str) {
        let _ = std::process::Command::new("osascript")
            .args(super::copy_png_args(path))
            .spawn();
    }

    pub fn paste_text() -> Option<String> {
        let out = std::process::Command::new("pbpaste").output().ok()?;
        Some(String::from_utf8_lossy(&out.stdout).into_owned())
    }

    pub fn open_url(url: &str) {
        let _ = std::process::Command::new("open").arg(url).spawn();
    }

    pub fn reveal(path: &Path) {
        let _ = std::process::Command::new("open")
            .arg("-R")
            .arg(path)
            .spawn();
    }

    pub fn run_in_terminal(cmd: &str) -> bool {
        std::process::Command::new("osascript")
            .args([
                "-e",
                "on run argv",
                "-e",
                "tell application \"Terminal\"",
                "-e",
                "activate",
                "-e",
                "do script (item 1 of argv)",
                "-e",
                "end tell",
                "-e",
                "end run",
                cmd,
            ])
            .status()
            .is_ok_and(|s| s.success())
    }

    /// macOS `AppleInterfaceStyle`.
    pub fn system_dark() -> bool {
        std::process::Command::new("defaults")
            .args(["read", "-g", "AppleInterfaceStyle"])
            .output()
            .map(|o| String::from_utf8_lossy(&o.stdout).trim() == "Dark")
            .unwrap_or(true)
    }

    /// macOS Reduce Motion.
    pub fn system_reduce_motion() -> bool {
        std::process::Command::new("defaults")
            .args(["read", "com.apple.universalaccess", "reduceMotion"])
            .output()
            .map(|o| String::from_utf8_lossy(&o.stdout).trim() == "1")
            .unwrap_or(false)
    }
}

#[cfg(not(target_os = "macos"))]
mod imp {
    use std::path::{Path, PathBuf};
    use std::sync::{Mutex, OnceLock};

    use super::linux;
    use crate::i18n::tr;

    pub fn choose_file(prompt: &str, filter: super::Filter<'_>) -> Option<PathBuf> {
        let mut d = rfd::FileDialog::new().set_title(prompt);
        if !filter.extensions.is_empty() {
            d = d.add_filter(filter.name, filter.extensions);
        }
        d.pick_file()
    }

    pub fn choose_folder(prompt: &str) -> Option<PathBuf> {
        rfd::FileDialog::new().set_title(prompt).pick_folder()
    }

    pub fn save_file(prompt: &str, name: &str) -> Option<PathBuf> {
        rfd::FileDialog::new()
            .set_title(prompt)
            .set_file_name(name)
            .save_file()
    }

    /// `zenity` (GNOME) or `kdialog` (KDE): the portal has no text prompt.
    pub fn ask_text(prompt: &str, default: &str) -> Result<Option<String>, String> {
        for (program, args) in linux::text_prompts(prompt, default) {
            match std::process::Command::new(&program).args(&args).output() {
                Ok(out) => {
                    let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
                    return Ok((out.status.success() && !s.is_empty()).then_some(s));
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(e) => return Err(e.to_string()),
            }
        }
        Err(tr!("Install zenity or kdialog to type a path here"))
    }

    /// One clipboard for the app's life: on X11 what was copied lives only
    /// as long as its owner, unless a clipboard manager takes it over.
    fn clipboard() -> &'static Mutex<Option<arboard::Clipboard>> {
        static CLIP: OnceLock<Mutex<Option<arboard::Clipboard>>> = OnceLock::new();
        CLIP.get_or_init(|| Mutex::new(arboard::Clipboard::new().ok()))
    }

    fn with_clipboard<T>(f: impl FnOnce(&mut arboard::Clipboard) -> Option<T>) -> Option<T> {
        let mut guard = clipboard().lock().unwrap_or_else(|e| e.into_inner());
        if guard.is_none() {
            *guard = arboard::Clipboard::new().ok();
        }
        guard.as_mut().and_then(f)
    }

    pub fn copy_text(text: &str) {
        let r = with_clipboard(|c| c.set_text(text.to_string()).ok());
        if r.is_none() {
            tracing::warn!("couldn't copy text to the clipboard");
        }
    }

    pub fn copy_png(path: &str) {
        let Some((width, height, rgba)) = linux::read_png_rgba(Path::new(path)) else {
            tracing::warn!("couldn't read {path} to copy it");
            return;
        };
        let image = arboard::ImageData {
            width,
            height,
            bytes: rgba.into(),
        };
        if with_clipboard(|c| c.set_image(image).ok()).is_none() {
            tracing::warn!("couldn't copy the image to the clipboard");
        }
    }

    pub fn paste_text() -> Option<String> {
        with_clipboard(|c| c.get_text().ok())
    }

    pub fn open_url(url: &str) {
        if let Err(e) = open::that_detached(url) {
            tracing::warn!("couldn't open {url}: {e}");
        }
    }

    pub fn reveal(path: &Path) {
        let dir = if path.is_dir() {
            path
        } else {
            path.parent().unwrap_or(path)
        };
        if let Err(e) = open::that_detached(dir) {
            tracing::warn!("couldn't open {}: {e}", dir.display());
        }
    }

    pub fn run_in_terminal(cmd: &str) -> bool {
        let env = std::env::var("TERMINAL").ok();
        for (program, args) in linux::terminals(cmd, env.as_deref()) {
            match std::process::Command::new(&program).args(&args).spawn() {
                Ok(_) => return true,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(e) => {
                    tracing::warn!("couldn't run {program}: {e}");
                    continue;
                }
            }
        }
        false
    }

    fn gsettings(key: &str) -> Option<String> {
        let out = std::process::Command::new("gsettings")
            .args(["get", "org.gnome.desktop.interface", key])
            .output()
            .ok()?;
        out.status
            .success()
            .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
    }

    fn kdeglobals() -> Option<String> {
        std::fs::read_to_string(dirs::config_dir()?.join("kdeglobals")).ok()
    }

    pub fn system_dark() -> bool {
        linux::dark(
            gsettings("color-scheme").as_deref(),
            gsettings("gtk-theme").as_deref(),
            kdeglobals().as_deref(),
        )
        .unwrap_or(true)
    }

    pub fn system_reduce_motion() -> bool {
        linux::reduce_motion(
            gsettings("enable-animations").as_deref(),
            kdeglobals().as_deref(),
        )
    }
}

/// Linux's pure parts, kept apart so they're tested on every host.
#[cfg_attr(target_os = "macos", allow(dead_code))]
mod linux {
    use std::path::Path;

    /// The terminal emulators to try, in order, each running `cmd` and then
    /// the user's shell, so the window stays open like Terminal.app's.
    pub fn terminals(cmd: &str, env: Option<&str>) -> Vec<(String, Vec<String>)> {
        let script = format!("{cmd}; exec \"${{SHELL:-sh}}\"");
        let sh = |flag: &str| {
            let mut v = vec![flag.to_string()];
            v.extend(["sh".into(), "-c".into(), script.clone()]);
            v
        };
        let mut out = Vec::new();
        if let Some(t) = env.map(str::trim).filter(|t| !t.is_empty()) {
            out.push((t.to_string(), sh("-e")));
        }
        out.push(("x-terminal-emulator".into(), sh("-e")));
        out.push(("gnome-terminal".into(), sh("--")));
        out.push(("konsole".into(), sh("-e")));
        out.push(("xfce4-terminal".into(), sh("-x")));
        out.push(("kitty".into(), sh("--")));
        out.push(("alacritty".into(), sh("-e")));
        out.push(("xterm".into(), sh("-e")));
        out
    }

    /// `zenity` then `kdialog`, asking for one line of text.
    pub fn text_prompts(prompt: &str, default: &str) -> Vec<(String, Vec<String>)> {
        vec![
            (
                "zenity".into(),
                vec![
                    "--entry".into(),
                    "--title=Jidr".into(),
                    format!("--text={prompt}"),
                    format!("--entry-text={default}"),
                ],
            ),
            (
                "kdialog".into(),
                vec![
                    "--title".into(),
                    "Jidr".into(),
                    "--inputbox".into(),
                    prompt.into(),
                    default.into(),
                ],
            ),
        ]
    }

    /// Dark mode from GNOME's `color-scheme` (`'prefer-dark'`), then its
    /// GTK theme's name, then KDE's colour scheme. `None`: no desktop said.
    pub fn dark(
        color_scheme: Option<&str>,
        gtk_theme: Option<&str>,
        kdeglobals: Option<&str>,
    ) -> Option<bool> {
        match color_scheme.map(|s| s.trim_matches('\'')) {
            Some("prefer-dark") => return Some(true),
            Some("prefer-light") => return Some(false),
            _ => {}
        }
        if let Some(theme) = gtk_theme {
            return Some(theme.to_ascii_lowercase().contains("dark"));
        }
        kde_value(kdeglobals?, "General", "ColorScheme")
            .map(|s| s.to_ascii_lowercase().contains("dark"))
    }

    /// GNOME's `enable-animations` set to `false`, or KDE's animation speed
    /// set to instant.
    pub fn reduce_motion(enable_animations: Option<&str>, kdeglobals: Option<&str>) -> bool {
        if enable_animations == Some("false") {
            return true;
        }
        kdeglobals
            .and_then(|k| kde_value(k, "KDE", "AnimationDurationFactor"))
            .and_then(|v| v.parse::<f64>().ok())
            .is_some_and(|f| f == 0.0)
    }

    /// `key=value` from `[section]` of an INI-style KDE file.
    fn kde_value<'a>(ini: &'a str, section: &str, key: &str) -> Option<&'a str> {
        let mut inside = false;
        for line in ini.lines().map(str::trim) {
            if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
                inside = name == section;
            } else if inside
                && let Some((k, v)) = line.split_once('=')
                && k.trim() == key
            {
                return Some(v.trim());
            }
        }
        None
    }

    /// A PNG file as 8-bit RGBA, for the clipboard.
    pub fn read_png_rgba(path: &Path) -> Option<(usize, usize, Vec<u8>)> {
        let file = std::fs::File::open(path).ok()?;
        let mut decoder = png::Decoder::new(std::io::BufReader::new(file));
        decoder.set_transformations(png::Transformations::normalize_to_color8());
        let mut reader = decoder.read_info().ok()?;
        let mut buf = vec![0; reader.output_buffer_size()?];
        let info = reader.next_frame(&mut buf).ok()?;
        buf.truncate(info.buffer_size());
        let (w, h) = (info.width as usize, info.height as usize);
        let rgba = match info.color_type {
            png::ColorType::Rgba => buf,
            png::ColorType::Rgb => buf
                .as_chunks::<3>()
                .0
                .iter()
                .flat_map(|p| [p[0], p[1], p[2], 255])
                .collect(),
            png::ColorType::GrayscaleAlpha => buf
                .as_chunks::<2>()
                .0
                .iter()
                .flat_map(|p| [p[0], p[0], p[0], p[1]])
                .collect(),
            png::ColorType::Grayscale => buf.iter().flat_map(|&g| [g, g, g, 255]).collect(),
            png::ColorType::Indexed => return None,
        };
        (rgba.len() == w * h * 4).then_some((w, h, rgba))
    }
}

#[cfg(test)]
mod tests {
    use super::linux::*;

    #[test]
    fn terminal_env_comes_first_and_the_window_stays_open() {
        let t = terminals("'/sdk/adb' -s 'R5' shell", Some("foot"));
        assert_eq!(t[0].0, "foot");
        assert_eq!(
            t[0].1,
            [
                "-e",
                "sh",
                "-c",
                "'/sdk/adb' -s 'R5' shell; exec \"${SHELL:-sh}\""
            ]
        );
        assert_eq!(t[1].0, "x-terminal-emulator");
        let gnome = t.iter().find(|(p, _)| p == "gnome-terminal").unwrap();
        assert_eq!(gnome.1[0], "--", "gnome-terminal's -e is deprecated");
        assert_eq!(terminals("x", Some("  "))[0].0, "x-terminal-emulator");
        assert_eq!(terminals("x", None)[0].0, "x-terminal-emulator");
    }

    #[test]
    fn text_prompts_pass_the_prompt_as_one_argument() {
        let p = text_prompts("Path; rm -rf ~", "/sdcard/Download/");
        assert_eq!(p[0].0, "zenity");
        assert!(p[0].1.contains(&"--text=Path; rm -rf ~".to_string()));
        assert_eq!(p[1].1[3], "Path; rm -rf ~");
    }

    #[test]
    fn dark_mode_from_gnome_then_gtk_then_kde() {
        assert_eq!(
            dark(Some("'prefer-dark'"), Some("'Adwaita'"), None),
            Some(true)
        );
        assert_eq!(
            dark(Some("'prefer-light'"), Some("'Adwaita-dark'"), None),
            Some(false)
        );
        assert_eq!(
            dark(Some("'default'"), Some("'Adwaita-dark'"), None),
            Some(true)
        );
        assert_eq!(
            dark(Some("'default'"), Some("'Adwaita'"), None),
            Some(false)
        );
        let kde = "[General]\nColorScheme=BreezeDark\n[KDE]\nAnimationDurationFactor=0\n";
        assert_eq!(dark(None, None, Some(kde)), Some(true));
        assert_eq!(
            dark(None, None, Some("[General]\nColorScheme=BreezeLight\n")),
            Some(false)
        );
        assert_eq!(dark(None, None, Some("[Icons]\nTheme=breeze\n")), None);
        assert_eq!(dark(None, None, None), None);
    }

    #[test]
    fn reduced_motion_from_gnome_or_kde() {
        assert!(reduce_motion(Some("false"), None));
        assert!(!reduce_motion(Some("true"), None));
        assert!(reduce_motion(
            None,
            Some("[KDE]\nAnimationDurationFactor=0\n")
        ));
        assert!(!reduce_motion(
            None,
            Some("[KDE]\nAnimationDurationFactor=0.5\n")
        ));
        assert!(!reduce_motion(
            None,
            Some("[General]\nAnimationDurationFactor=0\n")
        ));
        assert!(!reduce_motion(None, None));
    }

    #[test]
    fn pngs_become_rgba() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("a.png");
        let mut enc = png::Encoder::new(std::fs::File::create(&p).unwrap(), 2, 1);
        enc.set_color(png::ColorType::Rgb);
        enc.set_depth(png::BitDepth::Eight);
        enc.write_header()
            .unwrap()
            .write_image_data(&[1, 2, 3, 4, 5, 6])
            .unwrap();
        let (w, h, rgba) = read_png_rgba(&p).unwrap();
        assert_eq!((w, h), (2, 1));
        assert_eq!(rgba, [1, 2, 3, 255, 4, 5, 6, 255]);
        assert!(read_png_rgba(&dir.path().join("missing.png")).is_none());
    }

    /// Regression (review of PR #3): the path was spliced into the
    /// AppleScript with only `"` escaped, so a device name with `\` could
    /// close the string and run `do shell script` on the host.
    #[test]
    fn the_image_path_is_an_argument_not_script() {
        let evil = r#"/tmp/a\"&(do shell script "touch /tmp/pwned")--.png"#;
        let args = super::copy_png_args(evil);
        assert_eq!(args.last(), Some(&evil));
        assert!(args[..args.len() - 1].iter().all(|a| !a.contains("pwned")));
    }

    /// The script really reads its path from argv (macOS only).
    #[cfg(target_os = "macos")]
    #[test]
    fn osascript_takes_the_path_from_argv() {
        let tmp = tempfile::tempdir().unwrap();
        let marker = tmp.path().join("pwned");
        let evil = format!(
            r#"{}/a\"&(do shell script "touch {}")--.png"#,
            tmp.path().display(),
            marker.display()
        );
        let mut args = super::copy_png_args(&evil);
        // Same script, but echo the path back instead of touching the pasteboard.
        args[3] = "return item 1 of argv";
        let out = std::process::Command::new("osascript")
            .args(args)
            .output()
            .unwrap();
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), evil);
        assert!(!marker.exists());
    }
}
