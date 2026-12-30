//! Taking the border off other programs' windows, and keeping windows above the others.

use std::sync::{Mutex, PoisonError};

use super::*;
use windows::Win32::Foundation::{GetLastError, SetLastError, WIN32_ERROR};
use windows::Win32::UI::WindowsAndMessaging::{
    IsZoomed, SW_RESTORE, SWP_FRAMECHANGED, SWP_NOOWNERZORDER, SWP_NOZORDER, SetWindowLongW, ShowWindow, WINDOW_LONG_PTR_INDEX, WS_EX_CLIENTEDGE, WS_EX_DLGMODALFRAME,
    WS_EX_STATICEDGE, WS_EX_TOPMOST, WS_MAXIMIZEBOX, WS_SYSMENU, WS_THICKFRAME,
};

/// How a window was before its border went.
struct Before {
    pid: u32,
    style: u32,
    ex: u32,
    place: Rect,
}

static BEFORE: Mutex<Option<HashMap<isize, Before>>> = Mutex::new(None);

fn handle(id: &str) -> Result<HWND> {
    let h = usize::from_str_radix(id.trim_start_matches("0x"), 16).map(|h| HWND(h as *mut _))?;
    // SAFETY: only asks whether the handle is a window.
    if !unsafe { windows::Win32::UI::WindowsAndMessaging::IsWindow(Some(h)) }.as_bool() {
        bail!("the window no longer exists");
    }
    Ok(h)
}

fn pid_of(h: HWND) -> u32 {
    let mut pid = 0;
    unsafe { GetWindowThreadProcessId(h, Some(&mut pid)) };
    pid
}

fn set(h: HWND, index: WINDOW_LONG_PTR_INDEX, value: u32) -> Result<()> {
    // SAFETY: only changes style bits; 0 is also what a style of 0 gives, so the error tells.
    unsafe {
        SetLastError(WIN32_ERROR(0));
        if SetWindowLongW(h, index, value as i32) == 0 {
            GetLastError().ok().context("the window doesn't let Captare change it (is its program running as administrator?)")?;
        }
    }
    Ok(())
}

/// Whether Captare took the border off, and whether the window is kept above the others.
pub fn window_frame(id: &str) -> Option<(bool, bool)> {
    let h = handle(id).ok()?;
    let gone = BEFORE.lock().unwrap_or_else(PoisonError::into_inner).as_ref().is_some_and(|m| m.get(&(h.0 as isize)).is_some_and(|b| b.pid == pid_of(h)));
    // SAFETY: only reads the style.
    Some((gone, unsafe { GetWindowLongW(h, GWL_EXSTYLE) } as u32 & WS_EX_TOPMOST.0 != 0))
}

/// Take the border off and fill the monitor (or what the taskbar leaves of it), or put the
/// window back as it was.
pub fn set_borderless(id: &str, on: bool, keep_taskbar: bool) -> Result<()> {
    let h = handle(id)?;
    let key = h.0 as isize;
    let mut guard = BEFORE.lock().unwrap_or_else(PoisonError::into_inner);
    let all = guard.get_or_insert_default();
    all.retain(|k, b| pid_of(HWND(*k as *mut _)) == b.pid);
    if on == all.contains_key(&key) {
        return Ok(());
    }
    // SAFETY: plain calls on a window that may close at any time, which gives errors.
    unsafe {
        if IsIconic(h).as_bool() || IsZoomed(h).as_bool() {
            let _ = ShowWindow(h, SW_RESTORE);
        }
        let place = |r: Rect| SetWindowPos(h, None, r.x, r.y, r.w, r.h, SWP_FRAMECHANGED | SWP_NOZORDER | SWP_NOOWNERZORDER | SWP_NOACTIVATE).context("moving the window");
        if !on {
            if let Some(b) = all.get(&key) {
                set(h, GWL_STYLE, b.style)?;
                set(h, GWL_EXSTYLE, b.ex)?;
                place(b.place)?;
            }
            all.remove(&key);
            return Ok(());
        }
        let mut r = RECT::default();
        GetWindowRect(h, &mut r)?;
        let r = to_rect(&r);
        let mons = physical_monitors();
        let m = monitor_for(&mons, r).ok_or_else(|| anyhow!("no monitor"))?;
        let before = Before { pid: pid_of(h), style: GetWindowLongW(h, GWL_STYLE) as u32, ex: GetWindowLongW(h, GWL_EXSTYLE) as u32, place: r };
        set(h, GWL_STYLE, before.style & !(WS_CAPTION.0 | WS_MAXIMIZEBOX.0 | WS_SYSMENU.0 | WS_THICKFRAME.0))?;
        let ex = before.ex & !(WS_EX_CLIENTEDGE.0 | WS_EX_DLGMODALFRAME.0 | WS_EX_STATICEDGE.0);
        all.insert(key, before);
        set(h, GWL_EXSTYLE, ex)?;
        place(if keep_taskbar { m.work } else { m.physical })
    }
}

/// Keep a window above the others, or not.
pub fn set_above(id: &str, on: bool) -> Result<()> {
    let h = handle(id)?;
    let after = if on { HWND_TOPMOST } else { windows::Win32::UI::WindowsAndMessaging::HWND_NOTOPMOST };
    // SAFETY: only the order changes.
    unsafe { SetWindowPos(h, Some(after), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE) }.context("the window doesn't let Captare change it")
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::UI::WindowsAndMessaging::{CreateWindowExW, DestroyWindow, WINDOW_EX_STYLE, WS_OVERLAPPEDWINDOW};

    #[test]
    fn a_window_gets_its_border_back() {
        // A window of our own that is never shown.
        let h = unsafe { CreateWindowExW(WINDOW_EX_STYLE(0), windows::core::w!("STATIC"), windows::core::w!("probe"), WS_OVERLAPPEDWINDOW, 100, 100, 400, 300, None, None, None, None) }.unwrap();
        let id = format!("{:#x}", h.0 as usize);
        let style = || unsafe { GetWindowLongW(h, GWL_STYLE) } as u32;
        let place = || {
            let mut r = RECT::default();
            unsafe { GetWindowRect(h, &mut r) }.unwrap();
            to_rect(&r)
        };
        let (old, was) = (style(), place());
        set_borderless(&id, true, false).unwrap();
        assert_eq!(style() & WS_CAPTION.0, 0);
        assert_eq!(window_frame(&id), Some((true, false)));
        set_borderless(&id, true, false).unwrap();
        set_borderless(&id, false, false).unwrap();
        assert_eq!((style(), place()), (old, was));
        assert_eq!(window_frame(&id), Some((false, false)));
        unsafe { DestroyWindow(h) }.unwrap();
        assert!(set_borderless(&id, true, false).is_err());
    }
}
