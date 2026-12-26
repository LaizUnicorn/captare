//! Crash reports: an internal error (a Rust panic, which ends release builds) and a hard
//! crash (a memory fault in a driver or library) are written into the run's session file
//! ([`captare_core::logs::Session`]). The next start turns it into `logs/crash-TIME.txt`
//! and tells the user. Nothing is sent anywhere.

use std::sync::Mutex;
use std::sync::OnceLock;

use captare_core::logs::{self, LastRun, Session};

static SESSION: Mutex<Option<Session>> = Mutex::new(None);

/// Write panics into the log and the crash report; the usual message still goes to
/// standard error.
pub fn install_hook() {
    let usual = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        usual(info);
        let thread = std::thread::current();
        let what = info.payload().downcast_ref::<&str>().map(|s| s.to_string()).or_else(|| info.payload().downcast_ref::<String>().cloned()).unwrap_or_else(|| "unknown error".into());
        let place = info.location().map(|l| l.to_string()).unwrap_or_else(|| "an unknown place".into());
        let trace = std::backtrace::Backtrace::force_capture();
        let text = format!("internal error in thread \"{}\" at {place}: {what}\n{}{trace:#}", thread.name().unwrap_or("unnamed"), native::base());
        // The report first: the log could be what failed. (Never wait here: the thread may
        // hold the lock itself.)
        let ends = cfg!(panic = "abort") || crate::debug_hooks::flag(crate::debug_hooks::CRASH);
        if ends && let Ok(s) = SESSION.try_lock() && let Some(s) = &*s {
            s.crash(&text);
        }
        // From another thread: this one may be inside the logger. Don't wait long for it.
        let (tx, rx) = std::sync::mpsc::channel();
        let _ = std::thread::Builder::new().name("crash log".into()).spawn(move || {
            log::error!("{text}");
            log::logger().flush();
            let _ = tx.send(());
        });
        let _ = rx.recv_timeout(std::time::Duration::from_secs(2));
    }));
}

/// The app runs (it holds the instance lock): keep a session file, and say how the last
/// run ended if it didn't quit.
pub fn begin(about: &str) -> Option<LastRun> {
    let (session, last) = Session::begin(about);
    match session {
        Ok(s) => {
            native::install(&s);
            if let Ok(mut g) = SESSION.lock() {
                *g = Some(s);
            }
        }
        Err(e) => log::warn!("no crash reports for this run: {e}"),
    }
    match &last {
        Some(LastRun::Crashed(p)) => log::error!("the last run crashed; its report is {}", p.display()),
        Some(LastRun::Froze(p)) => log::error!("the last run stopped reacting and was then ended; its report is {}", p.display()),
        Some(LastRun::Vanished(why)) => log::warn!("the last run ended without quitting (ended by the system or a task manager, a power cut, or a crash that left no trace); {why}"),
        None => {}
    }
    last
}

/// Add a line to the run's session file.
pub fn note(mark: &str, text: &str) {
    if let Ok(g) = SESSION.lock() && let Some(s) = &*g {
        s.note(mark, text);
    }
}

/// Captare quits.
pub fn end() {
    log::info!("Captare quits");
    if let Some(s) = SESSION.lock().ok().and_then(|mut g| g.take()) {
        s.end();
    }
}

/// Text built without allocating: after a memory fault the allocator may be broken.
struct Fixed {
    buf: [u8; 1024],
    len: usize,
}

impl std::fmt::Write for Fixed {
    fn write_str(&mut self, s: &str) -> std::fmt::Result {
        let n = s.len().min(self.buf.len() - self.len);
        self.buf[self.len..self.len + n].copy_from_slice(&s.as_bytes()[..n]);
        self.len += n;
        Ok(())
    }
}

static HANDLE: OnceLock<isize> = OnceLock::new();

#[cfg(windows)]
mod native {
    use std::fmt::Write as _;
    use std::os::windows::io::AsRawHandle as _;

    use windows::Win32::Foundation::{HANDLE, HMODULE};
    use windows::Win32::Storage::FileSystem::{FlushFileBuffers, WriteFile};
    use windows::Win32::System::Diagnostics::Debug::{EXCEPTION_POINTERS, SetUnhandledExceptionFilter};
    use windows::Win32::System::LibraryLoader::{GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT, GetModuleFileNameW, GetModuleHandleExW};

    use super::*;

    pub fn install(s: &Session) {
        let _ = super::HANDLE.set(s.file().as_raw_handle() as isize);
        // SAFETY: the filter has the required signature and lives as long as the program.
        unsafe { SetUnhandledExceptionFilter(Some(filter)) };
    }

    /// Where the program is in memory: released ones have no names for the addresses in a
    /// trace, but with this they can be looked up.
    pub fn base() -> String {
        let mut m = HMODULE::default();
        // SAFETY: asks for the program's own module, which stays loaded.
        let _ = unsafe { GetModuleHandleExW(GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT, windows::core::PCWSTR::null(), &mut m) };
        format!("program loaded at {:#x}\n", m.0 as usize)
    }

    unsafe extern "system" fn filter(p: *const EXCEPTION_POINTERS) -> i32 {
        const CONTINUE_SEARCH: i32 = 0;
        // After quitting the file is closed; after a panic it has its report.
        if logs::crashed() || SESSION.try_lock().is_ok_and(|g| g.is_none()) {
            return CONTINUE_SEARCH;
        }
        // SAFETY: the system passes valid pointers; everything written goes to a local
        // buffer and the open session file.
        unsafe {
            let Some(r) = p.as_ref().and_then(|p| p.ExceptionRecord.as_ref()) else { return CONTINUE_SEARCH };
            let at = r.ExceptionAddress as usize;
            let code = r.ExceptionCode.0 as u32;
            let name = match code {
                0xC000_0005 => "memory access fault",
                0xC000_00FD => "stack overflow",
                0xC000_001D => "illegal instruction",
                0xC000_0094 => "division by zero",
                0xC000_0374 => "damaged memory",
                0xE06D_7363 => "C++ exception",
                _ => "system error",
            };
            let mut module = HMODULE::default();
            let mut path = [0u16; 260];
            let _ = GetModuleHandleExW(GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT, windows::core::PCWSTR(at as *const u16), &mut module);
            let n = if module.is_invalid() { 0 } else { GetModuleFileNameW(Some(module), &mut path) as usize };
            // The file name only.
            let start = path[..n].iter().rposition(|c| *c == u16::from(b'\\')).map_or(0, |i| i + 1);
            let mut t = Fixed { buf: [0; 1024], len: 0 };
            let _ = write!(t, "\n{} (hard crash)\n{name} (code {code:#010x}) at ", logs::CRASH_MARK);
            for c in char::decode_utf16(path[start..n].iter().copied()) {
                let _ = t.write_char(c.unwrap_or('?'));
            }
            let _ = write!(t, "+{:#x}", at.wrapping_sub(module.0 as usize));
            if code == 0xC000_0005 && r.NumberParameters >= 2 {
                let how = match r.ExceptionInformation[0] {
                    0 => "reading",
                    1 => "writing",
                    _ => "running",
                };
                let _ = write!(t, ", {how} address {:#x}", r.ExceptionInformation[1]);
            }
            let _ = t.write_str("\n");
            if let Some(h) = super::HANDLE.get() {
                let h = HANDLE(*h as *mut _);
                let _ = WriteFile(h, Some(&t.buf[..t.len]), None, None);
                let _ = FlushFileBuffers(h);
            }
        }
        // Windows goes on as usual (its own error report, then the end).
        CONTINUE_SEARCH
    }
}

#[cfg(unix)]
mod native {
    use std::fmt::Write as _;
    use std::os::fd::AsRawFd as _;

    use super::*;

    const SIGNALS: [(i32, &str); 5] =
        [(libc::SIGSEGV, "memory access fault (SIGSEGV)"), (libc::SIGBUS, "memory access fault (SIGBUS)"), (libc::SIGILL, "illegal instruction (SIGILL)"), (libc::SIGFPE, "arithmetic error (SIGFPE)"), (libc::SIGABRT, "ended by a library (SIGABRT)")];

    pub fn install(s: &Session) {
        let _ = super::HANDLE.set(s.file().as_raw_fd() as isize);
        for (sig, _) in SIGNALS {
            // SAFETY: a zeroed sigaction is valid, and the handler only uses calls that are
            // allowed in one. SA_RESETHAND: the signal's usual effect follows.
            unsafe {
                let mut a: libc::sigaction = std::mem::zeroed();
                a.sa_sigaction = handler as *const () as usize;
                a.sa_flags = libc::SA_SIGINFO | libc::SA_ONSTACK | libc::SA_RESETHAND;
                libc::sigemptyset(&mut a.sa_mask);
                if libc::sigaction(sig, &a, std::ptr::null_mut()) != 0 {
                    log::debug!("no crash report for signal {sig}: {}", std::io::Error::last_os_error());
                }
            }
        }
    }

    /// Where the program is in memory: released ones have no names for the addresses in a
    /// trace, but with this they can be looked up.
    pub fn base() -> String {
        let maps = std::fs::read_to_string("/proc/self/maps").unwrap_or_default();
        maps.split('-').next().filter(|a| !a.is_empty()).map(|a| format!("program loaded at 0x{a}\n")).unwrap_or_default()
    }

    extern "C" fn handler(sig: i32, info: *mut libc::siginfo_t, _: *mut libc::c_void) {
        // After a panic the report is there; after quitting the file is closed.
        if !logs::crashed() && !SESSION.try_lock().is_ok_and(|g| g.is_none()) {
            let name = SIGNALS.iter().find(|(s, _)| *s == sig).map_or("signal", |(_, n)| n);
            let mut t = Fixed { buf: [0; 1024], len: 0 };
            let _ = write!(t, "\n{} (hard crash)\n{name}", logs::CRASH_MARK);
            if !info.is_null() && matches!(sig, libc::SIGSEGV | libc::SIGBUS | libc::SIGILL | libc::SIGFPE) {
                // SAFETY: the kernel passes a valid siginfo; these signals carry an address.
                let _ = write!(t, " at address {:#x}", unsafe { (*info).si_addr() } as usize);
            }
            let _ = t.write_str("\n");
            if let Some(fd) = super::HANDLE.get() {
                // SAFETY: write and fsync are async-signal-safe; the buffer is local.
                unsafe {
                    libc::write(*fd as i32, t.buf.as_ptr().cast(), t.len);
                    libc::fsync(*fd as i32);
                }
            }
        }
        // SAFETY: raise is async-signal-safe. The handler was reset, so this ends the app
        // the way it would have without one.
        unsafe {
            libc::raise(sig);
        }
    }
}
