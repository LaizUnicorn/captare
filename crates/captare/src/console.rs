//! Text output in the terminal Captare was started from, on Windows.
//!
//! The released Captare is a windowed program (a console program would open a black window
//! whenever it is started from Explorer or at login). Windows gives such a program no
//! standard output when it is started in cmd or PowerShell, unless that is redirected to a
//! file or a pipe. [`attach`] connects it to the terminal's console for the time a command
//! runs; [`detach`] lets go again before the app itself starts, which must neither write
//! into the terminal nor end with it.
//!
//! Started straight from a shell, the shell doesn't wait for a windowed program, so its prompt
//! can come first. That is also why the console's input is left alone then: the shell is
//! reading it.
//!
//! `captare.com` (crates/captare-console, installed beside captare.exe and picked first by the
//! shells) fixes that: it is a console program that the shell waits for, runs captare.exe with
//! its own standard handles, waits and passes the exit code on. It sets [`LAUNCHER_ENV`], and
//! then the inherited handles are kept as they are, the input included, so questions such as
//! `captare history clear`'s can be answered. Joining the console still matters there: it is
//! how Ctrl+C reaches Captare. When the app itself starts, [`detach`] signals the launcher's
//! event so it returns instead of keeping the terminal busy until the app is quit.

use std::os::windows::io::IntoRawHandle as _;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use windows::Win32::Foundation::{CloseHandle, HANDLE, HANDLE_FLAG_INHERIT, HANDLE_FLAGS, SetHandleInformation};
use windows::Win32::Storage::FileSystem::{FILE_TYPE_UNKNOWN, GetFileType};
use windows::Win32::System::Console::{
    ATTACH_PARENT_PROCESS, AttachConsole, CONSOLE_MODE, FreeConsole, GetConsoleMode, GetStdHandle, STD_ERROR_HANDLE, STD_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, SetStdHandle,
};
use windows::Win32::System::Threading::SetEvent;

/// Set by `captare.com` to the inherited handle of the event signalled when the app starts.
/// The same name is in crates/captare-console.
pub const LAUNCHER_ENV: &str = "CAPTARE_CONSOLE_LAUNCHER";

static ATTACHED: AtomicBool = AtomicBool::new(false);
/// The launcher's event, 0 when not started by `captare.com`.
static LAUNCHER: AtomicUsize = AtomicUsize::new(0);

/// The handle, if there is one that leads somewhere.
fn current(which: STD_HANDLE) -> Option<HANDLE> {
    // SAFETY: both calls only look at a handle value; a bad one gives an error.
    unsafe { GetStdHandle(which).ok().filter(|h| !h.is_invalid() && GetFileType(*h) != FILE_TYPE_UNKNOWN) }
}

fn is_console(h: HANDLE) -> bool {
    let mut mode = CONSOLE_MODE::default();
    // SAFETY: a valid out pointer; a handle that is no console gives an error.
    unsafe { GetConsoleMode(h, &mut mode) }.is_ok()
}

fn set(which: STD_HANDLE, h: HANDLE) {
    // SAFETY: only stores the value for later GetStdHandle calls.
    let _ = unsafe { SetStdHandle(which, h) };
}

/// The handle value in [`LAUNCHER_ENV`]: digits only, not 0.
fn parse_launcher(value: &str) -> Option<usize> {
    value.bytes().all(|b| b.is_ascii_digit()).then(|| value.parse().ok()).flatten().filter(|&h| h != 0)
}

/// The launcher's event, if `captare.com` started this process. The variable goes, so that
/// programs Captare starts (its media helper, a restarted Captare) don't take it for theirs.
fn take_launcher() -> Option<HANDLE> {
    let value = std::env::var(LAUNCHER_ENV).ok();
    // SAFETY: called first thing in main, before any other thread exists.
    unsafe { std::env::remove_var(LAUNCHER_ENV) };
    let h = HANDLE(parse_launcher(&value?)? as *mut _);
    // Not handed on to programs Captare starts. This also checks that the handle exists.
    // SAFETY: only changes a flag; a bad handle gives an error.
    unsafe { SetHandleInformation(h, HANDLE_FLAG_INHERIT.0, HANDLE_FLAGS(0)) }.ok()?;
    Some(h)
}

/// Write to the console of the program that started this one, where standard output or
/// standard error lead nowhere. Does nothing without such a console (Explorer, autostart).
pub fn attach() {
    if let Some(event) = take_launcher() {
        LAUNCHER.store(event.0 as usize, Ordering::Relaxed);
        // The launcher's console: the real handles are inherited already and stay (attaching
        // may replace them); joining is for Ctrl+C and console modes.
        // SAFETY: only reads the stored values.
        let before = [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE].map(|s| (s, unsafe { GetStdHandle(s) }.unwrap_or_default()));
        // SAFETY: no arguments that could be invalid.
        if unsafe { AttachConsole(ATTACH_PARENT_PROCESS) }.is_ok() {
            ATTACHED.store(true, Ordering::Relaxed);
            for (which, h) in before {
                set(which, h);
            }
        }
        return;
    }
    let before = [STD_OUTPUT_HANDLE, STD_ERROR_HANDLE].map(|s| (s, current(s)));
    let input = current(STD_INPUT_HANDLE);
    if before.iter().all(|(_, h)| h.is_some()) {
        return;
    }
    // SAFETY: no arguments that could be invalid.
    if unsafe { AttachConsole(ATTACH_PARENT_PROCESS) }.is_err() {
        return;
    }
    ATTACHED.store(true, Ordering::Relaxed);
    // Attaching can set all three: redirected ones stay what they were.
    set(STD_INPUT_HANDLE, input.filter(|h| !is_console(*h)).unwrap_or_default());
    for (which, h) in before {
        let h = h.or_else(|| {
            let f = std::fs::OpenOptions::new().read(true).write(true).open("CONOUT$").ok()?;
            Some(HANDLE(f.into_raw_handle()))
        });
        set(which, h.unwrap_or_default());
    }
}

/// Let go of the console, if [`attach`] connected to one, and tell `captare.com` that the
/// app runs now, so it returns.
pub fn detach() {
    let launcher = LAUNCHER.swap(0, Ordering::Relaxed);
    let attached = ATTACHED.swap(false, Ordering::Relaxed);
    if launcher != 0 {
        // Inherited console handles: closed, so nothing holds on to the terminal once the
        // launcher has returned. Redirected ones stay, as without the launcher.
        for which in [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
            if let Some(h) = current(which).filter(|h| is_console(*h)) {
                set(which, HANDLE::default());
                // SAFETY: inherited for this process and no longer reachable through GetStdHandle.
                let _ = unsafe { CloseHandle(h) };
            }
        }
    } else if attached {
        for which in [STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
            if current(which).is_some_and(is_console) {
                set(which, HANDLE::default());
            }
        }
    }
    if attached {
        // SAFETY: nothing uses the console's handles any more.
        let _ = unsafe { FreeConsole() };
    }
    if launcher != 0 {
        // Left open: should the variable ever have come from elsewhere, closing could hit
        // one of Captare's own handles; signalling anything but an event just fails.
        // SAFETY: only signals; a handle that is no event gives an error.
        let _ = unsafe { SetEvent(HANDLE(launcher as *mut _)) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn launcher_value_is_a_handle_number() {
        assert_eq!(parse_launcher("1234"), Some(1234));
        for bad in ["", "0", "-5", "+5", " 12", "12 ", "0x10", "abc", "99999999999999999999999"] {
            assert_eq!(parse_launcher(bad), None, "{bad:?}");
        }
    }
}
