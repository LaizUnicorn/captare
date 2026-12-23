//! Progress on Captare's button in the taskbar: Windows' own, and on Linux the
//! `com.canonical.Unity.LauncherEntry` signal (KDE Plasma's task manager, Dash to Dock,
//! Dash to Panel, Unity).

/// What the button shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Progress {
    None,
    /// Under way, without a number.
    Busy,
    /// Percent done.
    Percent(u8),
}

/// Show `p` on the button of the window `hwnd`. Call it on the UI thread, where COM runs.
#[cfg(windows)]
pub fn show(hwnd: isize, p: Progress) {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
    use windows::Win32::UI::Shell::{ITaskbarList3, TBPF_INDETERMINATE, TBPF_NOPROGRESS, TBPF_NORMAL, TaskbarList};
    thread_local! {
        static BAR: std::cell::OnceCell<Option<ITaskbarList3>> = const { std::cell::OnceCell::new() };
    }
    BAR.with(|bar| {
        // SAFETY: COM runs on the UI thread; a handle whose window is gone only fails.
        let made = || unsafe { CoCreateInstance::<_, ITaskbarList3>(&TaskbarList, None, CLSCTX_INPROC_SERVER).and_then(|t| t.HrInit().map(|()| t)) };
        let Some(t) = bar.get_or_init(|| made().inspect_err(|e| log::debug!("no taskbar progress: {e}")).ok()) else { return };
        let hwnd = HWND(hwnd as *mut _);
        // SAFETY: as above.
        let r = unsafe {
            match p {
                Progress::None => t.SetProgressState(hwnd, TBPF_NOPROGRESS),
                Progress::Busy => t.SetProgressState(hwnd, TBPF_INDETERMINATE),
                Progress::Percent(n) => t.SetProgressState(hwnd, TBPF_NORMAL).and_then(|()| t.SetProgressValue(hwnd, u64::from(n), 100)),
            }
        };
        if let Err(e) = r {
            log::debug!("taskbar progress not shown: {e}");
        }
    });
}

/// Show `p` on the desktop entry's button, without waiting for it. One at a time, and only
/// the newest when several wait.
#[cfg(target_os = "linux")]
pub fn show_soon(p: Progress) {
    use std::sync::Mutex;
    /// What to show next, and whether a thread is at it.
    static NEXT: Mutex<(Option<Progress>, bool)> = Mutex::new((None, false));
    let mut next = NEXT.lock().unwrap_or_else(|e| e.into_inner());
    next.0 = Some(p);
    if std::mem::replace(&mut next.1, true) {
        return;
    }
    std::thread::spawn(|| {
        loop {
            let p = {
                let mut next = NEXT.lock().unwrap_or_else(|e| e.into_inner());
                let p = next.0.take();
                next.1 = p.is_some();
                p
            };
            let Some(p) = p else { return };
            show(p);
        }
    });
}

#[cfg(target_os = "linux")]
fn show(p: Progress) {
    use std::collections::HashMap;
    use zbus::zvariant::Value;
    let Some(bus) = crate::services::session_bus() else { return };
    let (visible, value) = match p {
        Progress::None => (false, 0.0),
        // The signal knows no "busy": an empty bar.
        Progress::Busy => (true, 0.0),
        Progress::Percent(n) => (true, f64::from(n) / 100.0),
    };
    let app = format!("application://{}.desktop", captare_core::APP_ID);
    let props: HashMap<&str, Value> = HashMap::from([("progress", Value::from(value)), ("progress-visible", Value::from(visible))]);
    if let Err(e) = bus.emit_signal(None::<&str>, "/com/captare/Captare", "com.canonical.Unity.LauncherEntry", "Update", &(app, props)) {
        log::debug!("taskbar progress not shown: {e}");
    }
}
