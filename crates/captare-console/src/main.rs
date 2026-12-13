//! `captare.com`: the console side of Captare on Windows.
//!
//! The released `captare.exe` is a windowed program, so that starting it from Explorer or at
//! sign-in opens no black console window. cmd and PowerShell don't wait for such a program:
//! its exit code is lost, its output lands after the next prompt, and it can't read the
//! terminal's input. This small console program is installed beside it as `captare.com`,
//! which shells pick before `captare.exe` when `captare` is typed. It runs `captare.exe` with
//! the same arguments and the same standard input, output and error, waits for it and exits
//! with its exit code.
//!
//! Ctrl+C reaches `captare.exe` through the shared console; this program ignores it and keeps
//! waiting for the exit code. When the command starts the app itself (tray, windows), the
//! app signals an event before it lets go of the console, and this program returns at once
//! instead of keeping the terminal busy until the app is quit. A plain start (`captare`,
//! `captare -b`) doesn't even wait for that: it starts the app detached and returns.

/// Set for `captare.exe` to the (inherited) handle of the event it signals when it becomes
/// the app. The same name is in `crates/captare/src/console.rs`.
#[cfg_attr(not(windows), allow(dead_code))]
const LAUNCHER_ENV: &str = "CAPTARE_CONSOLE_LAUNCHER";

/// The program this one stands in front of, in the same folder.
#[cfg_attr(not(windows), allow(dead_code))]
fn target_exe(this: &std::path::Path) -> std::path::PathBuf {
    this.with_file_name("captare.exe")
}

/// Whether the arguments only start the app, without a command: nothing to wait for and
/// nothing to print. Only the global options that make sense without a command count;
/// anything else (`--help`, actions, subcommands, mistakes) runs attached, so its output,
/// questions and exit code reach the terminal.
#[cfg_attr(not(windows), allow(dead_code))]
fn is_plain_start(args: &[std::ffi::OsString]) -> bool {
    args.iter().all(|a| match a.to_str() {
        Some("--background" | "--replace" | "--quiet") => true,
        // Short options, also combined (`-bq`).
        Some(s) => s.len() > 1 && s.starts_with('-') && !s.starts_with("--") && s[1..].chars().all(|c| matches!(c, 'b' | 'q')),
        None => false,
    })
}

/// What the launcher exits with for a finished child: its exit code as it is (Windows exit
/// codes are 32-bit; `std::process::exit` passes the value on unchanged).
#[cfg_attr(not(windows), allow(dead_code))]
fn exit_code(status: std::process::ExitStatus) -> i32 {
    status.code().unwrap_or(1)
}

#[cfg(windows)]
mod launcher {
    use std::os::windows::io::AsRawHandle as _;
    use std::os::windows::process::CommandExt as _;
    use std::process::{Command, Stdio};

    use windows_sys::Win32::Foundation::{CloseHandle, FALSE, HANDLE, TRUE, WAIT_OBJECT_0};
    use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;
    use windows_sys::Win32::System::Console::{CTRL_BREAK_EVENT, CTRL_C_EVENT, SetConsoleCtrlHandler};
    use windows_sys::Win32::System::Threading::{CREATE_NEW_PROCESS_GROUP, CreateEventW, DETACHED_PROCESS, INFINITE, WaitForMultipleObjects};
    use windows_sys::core::BOOL;

    /// Ctrl+C and Ctrl+Break go to every program on the console: `captare.exe` handles them
    /// (or ends), this program keeps waiting for its exit code. A handler function rather than
    /// `SetConsoleCtrlHandler(NULL, TRUE)`, since that setting would be inherited by
    /// `captare.exe` and make it ignore Ctrl+C too.
    unsafe extern "system" fn ignore(ctrl: u32) -> BOOL {
        if ctrl == CTRL_C_EVENT || ctrl == CTRL_BREAK_EVENT { TRUE } else { FALSE }
    }

    pub fn run() -> std::io::Result<i32> {
        let exe = super::target_exe(&std::env::current_exe()?);
        let args: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();
        let mut cmd = Command::new(&exe);
        cmd.args(&args).env_remove(super::LAUNCHER_ENV);
        if super::is_plain_start(&args) {
            // Not on this console at all: closing the terminal or Ctrl+C there doesn't touch
            // the app, and the prompt comes back right away.
            cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).creation_flags(CREATE_NEW_PROCESS_GROUP | DETACHED_PROCESS);
            cmd.spawn()?;
            return Ok(0);
        }
        // SAFETY: a valid function for the whole life of the process.
        unsafe { SetConsoleCtrlHandler(Some(ignore), TRUE) };
        let inherit = SECURITY_ATTRIBUTES { nLength: size_of::<SECURITY_ATTRIBUTES>() as u32, lpSecurityDescriptor: std::ptr::null_mut(), bInheritHandle: TRUE };
        // SAFETY: valid attributes, no name; manual reset, not signalled.
        let event: HANDLE = unsafe { CreateEventW(&inherit, TRUE, FALSE, std::ptr::null()) };
        if event.is_null() {
            return Err(std::io::Error::last_os_error());
        }
        cmd.env(super::LAUNCHER_ENV, (event as usize).to_string());
        let spawned = cmd.spawn();
        let mut child = match spawned {
            Ok(c) => c,
            Err(e) => {
                // SAFETY: our own handle, closed once.
                unsafe { CloseHandle(event) };
                return Err(e);
            }
        };
        let handles = [child.as_raw_handle() as HANDLE, event];
        // SAFETY: two valid handles, both open until this returns.
        let woke = unsafe { WaitForMultipleObjects(2, handles.as_ptr(), FALSE, INFINITE) };
        // SAFETY: our own handle, closed once.
        unsafe { CloseHandle(event) };
        // The process comes first: when both are signalled, its exit code wins.
        if woke == WAIT_OBJECT_0 + 1 {
            // The app runs now and has let go of the console.
            return Ok(0);
        }
        Ok(super::exit_code(child.wait()?))
    }
}

#[cfg(windows)]
fn main() {
    let code = launcher::run().unwrap_or_else(|e| {
        eprintln!("captare: error: can't run captare.exe: {e}");
        1
    });
    std::process::exit(code);
}

/// Only Windows needs this: elsewhere `captare` is a console program already.
#[cfg(not(windows))]
fn main() {
    eprintln!("captare-console is only used on Windows; run captare");
    std::process::exit(2);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsString;

    fn plain(args: &[&str]) -> bool {
        is_plain_start(&args.iter().map(OsString::from).collect::<Vec<_>>())
    }

    #[test]
    fn plain_starts_detach() {
        assert!(plain(&[]));
        assert!(plain(&["-b"]));
        assert!(plain(&["--background"]));
        assert!(plain(&["-bq", "--replace"]));
        assert!(plain(&["--quiet"]));
    }

    #[test]
    fn everything_else_waits() {
        for args in [&["--version"][..], &["-h"], &["--help"], &["region"], &["history", "clear"], &["-b", "region"], &["--json"], &["-"], &["--"], &["-bx"], &["--workflow", "x"], &["--bogus"]] {
            assert!(!plain(args), "{args:?}");
        }
    }

    #[test]
    fn target_is_beside_the_launcher() {
        let dir = std::path::Path::new("some").join("dir");
        assert_eq!(target_exe(&dir.join("captare.com")), dir.join("captare.exe"));
        assert_eq!(target_exe(&dir.join("captare-console.exe")), dir.join("captare.exe"));
    }

    #[cfg(windows)]
    #[test]
    fn exit_codes_pass_through() {
        use std::os::windows::process::ExitStatusExt as _;
        use std::process::ExitStatus;
        for code in [0u32, 1, 2, 3, 130, 0xC000_013A] {
            assert_eq!(exit_code(ExitStatus::from_raw(code)) as u32, code);
        }
    }

    #[cfg(unix)]
    #[test]
    fn exit_codes_pass_through() {
        use std::os::unix::process::ExitStatusExt as _;
        use std::process::ExitStatus;
        for code in [0, 1, 2, 3, 130] {
            assert_eq!(exit_code(ExitStatus::from_raw(code << 8)), code);
        }
        // Killed by a signal: no code.
        assert_eq!(exit_code(ExitStatus::from_raw(9)), 1);
    }
}
