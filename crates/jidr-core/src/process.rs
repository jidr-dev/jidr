//! Child processes without console windows.

/// `CREATE_NO_WINDOW` from the Win32 process-creation flags.
pub const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// `no_console()` on `std` and `tokio` commands: on Windows the child gets no
/// console window, so a windowless daemon or app doesn't flash one for each
/// `adb.exe` call. Elsewhere it does nothing.
///
/// It sets the creation flags outright, so call it before anything else
/// that sets them. A command that needs the user's terminal (an interactive
/// `adb shell`) must not use it.
pub trait NoConsole {
    fn no_console(&mut self) -> &mut Self;
}

impl NoConsole for std::process::Command {
    fn no_console(&mut self) -> &mut Self {
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            self.creation_flags(CREATE_NO_WINDOW);
        }
        self
    }
}

impl NoConsole for tokio::process::Command {
    fn no_console(&mut self) -> &mut Self {
        #[cfg(windows)]
        self.creation_flags(CREATE_NO_WINDOW);
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chains_and_still_runs() {
        let exe = std::env::current_exe().unwrap();
        let status = std::process::Command::new(&exe)
            .no_console()
            .arg("--list")
            .stdout(std::process::Stdio::null())
            .status()
            .unwrap();
        assert!(status.success());
        let mut cmd = tokio::process::Command::new(&exe);
        cmd.no_console().arg("--list");
    }
}
