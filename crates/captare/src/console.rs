//! Text output in the terminal Captare was started from, on Windows.
//!
//! The released Captare is a windowed program (a console program would open a black window
//! whenever it is started from Explorer or at login). Windows gives such a program no
//! standard output when it is started in cmd or PowerShell, unless that is redirected to a
//! file or a pipe. [`attach`] connects it to the terminal's console for the time a command
//! runs; [`detach`] lets go again before the app itself starts, which must neither write
//! into the terminal nor end with it.
//!
//! The shell doesn't wait for a windowed program, so its prompt can come first. That is also
//! why the console's input is left alone: the shell is reading it.

use std::os::windows::io::IntoRawHandle as _;
use std::sync::atomic::{AtomicBool, Ordering};

use windows::Win32::Foundation::HANDLE;
use windows::Win32::Storage::FileSystem::{FILE_TYPE_UNKNOWN, GetFileType};
use windows::Win32::System::Console::{
    ATTACH_PARENT_PROCESS, AttachConsole, CONSOLE_MODE, FreeConsole, GetConsoleMode, GetStdHandle, STD_ERROR_HANDLE, STD_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, SetStdHandle,
};

static ATTACHED: AtomicBool = AtomicBool::new(false);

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

/// Write to the console of the program that started this one, where standard output or
/// standard error lead nowhere. Does nothing without such a console (Explorer, autostart).
pub fn attach() {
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

/// Let go of the console, if [`attach`] connected to one.
pub fn detach() {
    if !ATTACHED.swap(false, Ordering::Relaxed) {
        return;
    }
    for which in [STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
        if current(which).is_some_and(is_console) {
            set(which, HANDLE::default());
        }
    }
    // SAFETY: nothing uses the console's handles any more.
    let _ = unsafe { FreeConsole() };
}
