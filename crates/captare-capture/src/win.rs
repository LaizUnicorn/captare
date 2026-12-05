//! Windows backend: GDI BitBlt capture per monitor at physical resolution with
//! per-monitor-v2 DPI awareness.
//!
//! Coordinates: Windows reports physical pixels (the process is per-monitor-v2 DPI
//! aware), while gpui places windows in logical units, each monitor's physical origin
//! and size divided by its scale (dpi / 96). Captare's "logical" rectangles follow gpui
//! so the overlay covers each monitor and window outlines line up at any display
//! scaling: monitors and windows are converted here, and captures still grab the
//! physical pixels.

use std::path::Path;
use std::sync::Once;

use anyhow::{anyhow, bail, Context, Result};
use captare_core::{Layout, Monitor, Rect};
use image::RgbaImage;
use windows::core::{BOOL, PCWSTR, PWSTR};
use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM, POINT, RECT};
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS};
use windows::Win32::Graphics::Gdi::{
    BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject, EnumDisplayMonitors, GetDC, GetDIBits,
    GetMonitorInfoW, ReleaseDC, SelectObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, CAPTUREBLT, DIB_RGB_COLORS, HDC,
    HMONITOR, MONITORINFO, MONITORINFOEXW, SRCCOPY,
};
use windows::Win32::System::Threading::{OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, VK_CONTROL, VK_ESCAPE, VK_LBUTTON, VK_LWIN, VK_MENU, VK_PAUSE, VK_RWIN, VK_SCROLL, VK_SHIFT, VK_SNAPSHOT,
};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::{
    RemovePropW, SetWindowPos, HWND_TOPMOST, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
    DrawIconEx, EnumWindows, GetAncestor, GetClassNameW, GetCursorInfo, GetCursorPos, GetForegroundWindow, GetWindowLongW,
    GetWindowTextLengthW, GetWindowTextW, GetWindowThreadProcessId, IsIconic, IsWindowVisible, WindowFromPoint, CURSORINFO, CURSOR_SHOWING,
    DI_NORMAL, GA_ROOT, GWL_EXSTYLE, SW_SHOWNORMAL, WS_EX_LAYERED, WS_EX_TOOLWINDOW, WS_EX_TRANSPARENT,
};

use crate::{Backend, MonitorShot, WindowInfo, WindowShot};

static DPI: Once = Once::new();

fn ensure_dpi_awareness() {
    DPI.call_once(|| {
        // SAFETY: process-wide setting, called once before any window/DC queries.
        unsafe {
            let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        }
    });
}

pub(crate) struct WinBackend;

impl WinBackend {
    pub fn new() -> Result<WinBackend> {
        ensure_dpi_awareness();
        Ok(WinBackend)
    }
}

fn to_rect(r: &RECT) -> Rect {
    Rect::new(r.left, r.top, r.right - r.left, r.bottom - r.top)
}

unsafe extern "system" fn monitor_cb(hmon: HMONITOR, _hdc: HDC, _rc: *mut RECT, data: LPARAM) -> BOOL {
    // SAFETY: `data` is the &mut Vec passed by `layout()` and outlives the enumeration.
    let list = unsafe { &mut *(data.0 as *mut Vec<HMONITOR>) };
    list.push(hmon);
    BOOL(1)
}

/// A monitor with its rectangle in physical (virtual-screen) pixels.
struct Mon {
    monitor: Monitor,
    physical: Rect,
}

fn monitors() -> Vec<Monitor> {
    physical_monitors().into_iter().map(|m| m.monitor).collect()
}

/// gpui's logical rectangle for a monitor at physical `r` with `scale`.
fn monitor_logical(r: Rect, scale: f64) -> Rect {
    let f = |v: i32| (v as f64 / scale).round() as i32;
    Rect::new(f(r.x), f(r.y), f(r.w), f(r.h))
}

/// The monitor holding most of physical rectangle `r` (else the nearest to its centre).
fn monitor_for(mons: &[Mon], r: Rect) -> Option<&Mon> {
    let best = mons.iter().filter_map(|m| m.physical.intersect(&r).map(|i| (i.area(), m))).max_by_key(|(a, _)| *a).map(|(_, m)| m);
    best.or_else(|| {
        let (cx, cy) = (r.x as i64 + r.w as i64 / 2, r.y as i64 + r.h as i64 / 2);
        mons.iter().min_by_key(|m| {
            let (mx, my) = (m.physical.x as i64 + m.physical.w as i64 / 2, m.physical.y as i64 + m.physical.h as i64 / 2);
            (mx - cx).pow(2) + (my - cy).pow(2)
        })
    })
}

/// Physical rectangle `r` in Captare's logical coordinates, by the monitor it is on.
fn to_logical(mons: &[Mon], r: Rect) -> Rect {
    let Some(m) = monitor_for(mons, r) else { return r };
    let s = m.monitor.scale.max(0.1);
    let f = |v: i32| (v as f64 / s).round() as i32;
    Rect::new(m.monitor.logical.x + f(r.x - m.physical.x), m.monitor.logical.y + f(r.y - m.physical.y), f(r.w), f(r.h))
}

/// Logical rectangle `r` in physical virtual-screen pixels (for gdigrab), by the
/// monitor holding its centre.
pub(crate) fn to_screen_pixels(r: Rect) -> Rect {
    to_physical(&physical_monitors(), r)
}

fn to_physical(mons: &[Mon], r: Rect) -> Rect {
    let (cx, cy) = (r.x + r.w / 2, r.y + r.h / 2);
    let Some(m) = mons.iter().find(|m| m.monitor.logical.contains(cx, cy)).or_else(|| mons.iter().find(|m| m.monitor.logical.intersect(&r).is_some())) else {
        return r;
    };
    let s = m.monitor.scale;
    let f = |v: i32| (v as f64 * s).round() as i32;
    Rect::new(m.physical.x + f(r.x - m.monitor.logical.x), m.physical.y + f(r.y - m.monitor.logical.y), f(r.w), f(r.h))
}

fn physical_monitors() -> Vec<Mon> {
    let mut handles: Vec<HMONITOR> = Vec::new();
    // SAFETY: callback only pushes into the Vec we pass by pointer.
    unsafe {
        let _ = EnumDisplayMonitors(None, None, Some(monitor_cb), LPARAM(&mut handles as *mut _ as isize));
    }
    handles
        .into_iter()
        .filter_map(|h| {
            let mut info = MONITORINFOEXW::default();
            info.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
            // SAFETY: info is a properly sized MONITORINFOEXW.
            unsafe { GetMonitorInfoW(h, &mut info as *mut _ as *mut MONITORINFO) }.as_bool().then_some(())?;
            let (mut dx, mut dy) = (96u32, 96u32);
            // SAFETY: valid monitor handle and out pointers.
            let _ = unsafe { GetDpiForMonitor(h, MDT_EFFECTIVE_DPI, &mut dx, &mut dy) };
            let r = to_rect(&info.monitorInfo.rcMonitor);
            let scale = if dx == 0 { 1.0 } else { dx as f64 / 96.0 };
            let name_len = info.szDevice.iter().position(|c| *c == 0).unwrap_or(info.szDevice.len());
            let name = String::from_utf16_lossy(&info.szDevice[..name_len]);
            let monitor = Monitor {
                description: name.trim_start_matches(r"\\.\").to_string(),
                name,
                logical: monitor_logical(r, scale),
                physical_width: r.w.max(0) as u32,
                physical_height: r.h.max(0) as u32,
                scale,
                refresh_mhz: 0,
                primary: info.monitorInfo.dwFlags & 1 != 0,
            };
            Some(Mon { monitor, physical: r })
        })
        .collect()
}

/// BitBlt a virtual-screen rectangle into an RGBA image.
fn grab(r: Rect, cursor: bool) -> Result<RgbaImage> {
    if r.is_empty() || r.w > 32768 || r.h > 32768 {
        bail!("invalid capture rectangle");
    }
    // SAFETY: standard GDI capture sequence; every handle is released below.
    unsafe {
        let screen = GetDC(None);
        if screen.is_invalid() {
            bail!("GetDC failed");
        }
        let mem = CreateCompatibleDC(Some(screen));
        let bmp = CreateCompatibleBitmap(screen, r.w, r.h);
        let old = SelectObject(mem, bmp.into());
        let ok = BitBlt(mem, 0, 0, r.w, r.h, Some(screen), r.x, r.y, SRCCOPY | CAPTUREBLT).is_ok();
        if ok && cursor {
            let mut ci = CURSORINFO { cbSize: std::mem::size_of::<CURSORINFO>() as u32, ..Default::default() };
            if GetCursorInfo(&mut ci).is_ok() && ci.flags == CURSOR_SHOWING {
                let _ = DrawIconEx(mem, ci.ptScreenPos.x - r.x, ci.ptScreenPos.y - r.y, ci.hCursor.into(), 0, 0, 0, None, DI_NORMAL);
            }
        }
        let mut bi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: r.w,
                biHeight: -r.h, // top-down
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut buf = vec![0u8; r.w as usize * r.h as usize * 4];
        let lines = GetDIBits(mem, bmp, 0, r.h as u32, Some(buf.as_mut_ptr().cast()), &mut bi, DIB_RGB_COLORS);
        SelectObject(mem, old);
        let _ = DeleteObject(bmp.into());
        let _ = DeleteDC(mem);
        ReleaseDC(None, screen);
        if !ok || lines == 0 {
            bail!("BitBlt/GetDIBits failed");
        }
        crate::util::bgra_to_rgba(&buf, r.w as u32, r.h as u32, r.w as usize * 4, false, false).ok_or_else(|| anyhow!("bad bitmap"))
    }
}

fn window_text(hwnd: HWND) -> String {
    // SAFETY: buffer sized from GetWindowTextLengthW (+1 for NUL).
    unsafe {
        let len = GetWindowTextLengthW(hwnd).max(0) as usize;
        if len == 0 {
            return String::new();
        }
        let mut buf = vec![0u16; len + 1];
        let n = GetWindowTextW(hwnd, &mut buf).max(0) as usize;
        String::from_utf16_lossy(&buf[..n])
    }
}

fn class_name(hwnd: HWND) -> String {
    let mut buf = [0u16; 256];
    // SAFETY: the buffer outlives the call, which writes at most its length.
    let n = unsafe { GetClassNameW(hwnd, &mut buf) }.max(0) as usize;
    String::from_utf16_lossy(&buf[..n])
}

/// The taskbars (main and other monitors'): tool windows, yet worth snapping to, as in ShareX.
fn is_taskbar(class: &str) -> bool {
    matches!(class, "Shell_TrayWnd" | "Shell_SecondaryTrayWnd")
}

/// Click-through windows: the pointer passes them to whatever is below, so they are not
/// something to pick. Overlays (games, GPU tools, screen annotators, remote-control apps)
/// stretch these over the whole screen; listed, they hid every window beneath them.
fn is_click_through(ex_style: u32) -> bool {
    ex_style & WS_EX_TRANSPARENT.0 != 0 && ex_style & WS_EX_LAYERED.0 != 0
}

fn process_name(pid: u32) -> String {
    // SAFETY: limited-information handle, closed before returning.
    unsafe {
        let Ok(h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else { return String::new() };
        let mut buf = vec![0u16; 1024];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len).is_ok();
        let _ = CloseHandle(h);
        if !ok {
            return String::new();
        }
        let full = String::from_utf16_lossy(&buf[..len as usize]);
        Path::new(&full).file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or(full)
    }
}

/// A window's details, with `logical` still in physical pixels (see [`to_logical`]).
fn window_info(hwnd: HWND, active: HWND) -> Option<WindowInfo> {
    // SAFETY: read-only window queries on a handle from EnumWindows/WindowFromPoint.
    unsafe {
        if !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() {
            return None;
        }
        let ex = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
        let taskbar = is_taskbar(&class_name(hwnd));
        if (ex & WS_EX_TOOLWINDOW.0 != 0 && !taskbar) || is_click_through(ex) {
            return None;
        }
        let mut cloaked: u32 = 0;
        let _ = DwmGetWindowAttribute(hwnd, DWMWA_CLOAKED, &mut cloaked as *mut _ as *mut _, 4);
        if cloaked != 0 {
            return None;
        }
        let mut rc = RECT::default();
        DwmGetWindowAttribute(hwnd, DWMWA_EXTENDED_FRAME_BOUNDS, &mut rc as *mut _ as *mut _, std::mem::size_of::<RECT>() as u32).ok()?;
        let r = to_rect(&rc);
        if r.is_empty() {
            return None;
        }
        let mut title = window_text(hwnd);
        if title.is_empty() {
            if !taskbar {
                return None;
            }
            title = "Taskbar".into();
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        Some(WindowInfo {
            id: format!("{:#x}", hwnd.0 as usize),
            title,
            app_id: process_name(pid),
            logical: r,
            pid: (pid != 0).then_some(pid),
            active: hwnd == active,
        })
    }
}

unsafe extern "system" fn enum_cb(hwnd: HWND, data: LPARAM) -> BOOL {
    // SAFETY: `data` points at the Vec owned by `windows_list`.
    let list = unsafe { &mut *(data.0 as *mut Vec<HWND>) };
    list.push(hwnd);
    BOOL(1)
}

fn windows_list(mons: &[Mon]) -> Vec<WindowInfo> {
    let mut hwnds: Vec<HWND> = Vec::new();
    // SAFETY: callback only pushes handles; EnumWindows enumerates top-down in z-order.
    unsafe {
        let _ = EnumWindows(Some(enum_cb), LPARAM(&mut hwnds as *mut _ as isize));
    }
    let active = unsafe { GetForegroundWindow() };
    hwnds
        .into_iter()
        .filter_map(|h| window_info(h, active))
        .map(|mut w| {
            w.logical = to_logical(mons, w.logical);
            w
        })
        .collect()
}

impl Backend for WinBackend {
    fn name(&self) -> &'static str {
        "gdi"
    }

    fn layout(&self) -> Result<Layout> {
        Ok(Layout { monitors: monitors() })
    }

    fn capture_monitors(&self, show_cursor: bool) -> Result<Vec<MonitorShot>> {
        physical_monitors().into_iter().map(|m| Ok(MonitorShot { image: grab(m.physical, show_cursor)?, monitor: m.monitor })).collect()
    }

    fn capture_active_window(&self, show_cursor: bool, _decorations: bool) -> Result<WindowShot> {
        let active = unsafe { GetForegroundWindow() };
        let info = window_info(active, active).ok_or_else(|| anyhow!("no capturable foreground window"))?;
        window_shot(info, show_cursor)
    }

    fn capture_window_interactive(&self, show_cursor: bool, decorations: bool) -> Result<WindowShot> {
        let _ = decorations;
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        // Wait for the button to be released first, then for a fresh click.
        let pressed = |vk: i32| unsafe { (GetAsyncKeyState(vk) as u16 & 0x8000) != 0 };
        while pressed(VK_LBUTTON.0 as i32) {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        loop {
            if pressed(VK_ESCAPE.0 as i32) {
                bail!("capture cancelled");
            }
            if pressed(VK_LBUTTON.0 as i32) {
                break;
            }
            if std::time::Instant::now() > deadline {
                bail!("window selection timed out");
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let mut p = POINT::default();
        unsafe { GetCursorPos(&mut p) }.context("GetCursorPos")?;
        let hwnd = unsafe { GetAncestor(WindowFromPoint(p), GA_ROOT) };
        let info = window_info(hwnd, hwnd).ok_or_else(|| anyhow!("no capturable window under the pointer"))?;
        window_shot(info, show_cursor)
    }

    fn windows(&self) -> Result<Vec<WindowInfo>> {
        Ok(windows_list(&physical_monitors()))
    }

    fn cursor_position(&self) -> Option<(i32, i32)> {
        let mut p = POINT::default();
        unsafe { GetCursorPos(&mut p) }.ok()?;
        let r = to_logical(&physical_monitors(), Rect::new(p.x, p.y, 1, 1));
        Some((r.x, r.y))
    }
}

/// Grab a window at its physical rectangle (`info.logical` as `window_info` returns it)
/// and report it in logical coordinates.
fn window_shot(mut info: WindowInfo, show_cursor: bool) -> Result<WindowShot> {
    let mons = physical_monitors();
    let physical = info.logical;
    let scale = monitor_for(&mons, physical).map(|m| m.monitor.scale).unwrap_or(1.0);
    let image = grab(physical, show_cursor)?;
    info.logical = to_logical(&mons, physical);
    Ok(WindowShot { image, info: Some(info), scale })
}

/// A key gpui reports no events for on Windows (Print Screen, Pause, Scroll Lock) that is
/// down right now, as an accelerator with the modifiers held: `"Ctrl+Print"`. Polled by
/// the shortcut recorder, which would otherwise never see the most common capture key.
pub fn pressed_special_key() -> Option<String> {
    let down = |vk: u16| unsafe { (GetAsyncKeyState(vk as i32) as u16 & 0x8000) != 0 };
    // Print Screen often never shows as held (Windows sends it on release only), so also
    // take "pressed since the last poll".
    let hit = |vk: u16| unsafe { (GetAsyncKeyState(vk as i32) as u16 & 0x8001) != 0 };
    let key = [(VK_SNAPSHOT, "Print"), (VK_PAUSE, "Pause"), (VK_SCROLL, "ScrollLock")].into_iter().find(|(vk, _)| hit(vk.0))?.1;
    let mut parts = Vec::new();
    for (on, name) in [(down(VK_CONTROL.0), "Ctrl"), (down(VK_MENU.0), "Alt"), (down(VK_SHIFT.0), "Shift"), (down(VK_LWIN.0) || down(VK_RWIN.0), "Meta")] {
        if on {
            parts.push(name);
        }
    }
    parts.push(key);
    Some(parts.join("+"))
}

/// Put a capture overlay window (`hwnd`, a raw window handle) above everything,
/// including the taskbar and other always-on-top windows, as ShareX's does. gpui marks its
/// windows "NonRudeHWND", which tells the taskbar to stay in front of a window covering
/// the screen: the overlay must not have it.
pub fn raise_overlay(hwnd: isize) {
    let hwnd = HWND(hwnd as *mut _);
    let name = wide("NonRudeHWND");
    // SAFETY: a valid window handle of this process and a NUL-terminated name.
    unsafe {
        let _ = RemovePropW(hwnd, PCWSTR(name.as_ptr()));
        let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
    }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Open a URI with the default handler (ShellExecuteW "open").
pub(crate) fn shell_open(uri: &str) -> Result<()> {
    let (verb, target) = (wide("open"), wide(uri));
    // SAFETY: NUL-terminated wide strings that outlive the call.
    let r = unsafe { ShellExecuteW(None, PCWSTR(verb.as_ptr()), PCWSTR(target.as_ptr()), PCWSTR::null(), PCWSTR::null(), SW_SHOWNORMAL) };
    if r.0 as isize <= 32 {
        bail!("ShellExecuteW failed ({})", r.0 as isize);
    }
    Ok(())
}

/// Reveal a file in Explorer with it selected.
pub(crate) fn reveal(path: &Path) -> Result<()> {
    let mut arg = std::ffi::OsString::from("/select,");
    arg.push(path.as_os_str());
    std::process::Command::new("explorer.exe").arg(arg).spawn().context("starting explorer")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mon(name: &str, physical: Rect, scale: f64) -> Mon {
        let monitor = Monitor {
            name: name.into(),
            description: name.into(),
            logical: monitor_logical(physical, scale),
            physical_width: physical.w as u32,
            physical_height: physical.h as u32,
            scale,
            refresh_mhz: 0,
            primary: physical.x == 0,
        };
        Mon { monitor, physical }
    }

    #[test]
    fn click_through_overlays_are_not_windows() {
        // A full-screen click-through overlay (layered + transparent + topmost).
        assert!(is_click_through(0x0828_0028));
        // An ordinary window, and a layered one that still takes clicks.
        assert!(!is_click_through(0x100));
        assert!(!is_click_through(0x0008_0100));
        assert!(is_taskbar("Shell_TrayWnd") && is_taskbar("Shell_SecondaryTrayWnd") && !is_taskbar("CabinetWClass"));
    }

    #[test]
    fn rectangles_follow_gpui_logical_units() {
        // 4K at 150 % with a 1080p monitor at 100 % to its right.
        let mons = [mon("A", Rect::new(0, 0, 3840, 2160), 1.5), mon("B", Rect::new(3840, 0, 1920, 1080), 1.0)];
        assert_eq!(mons[0].monitor.logical, Rect::new(0, 0, 2560, 1440));
        assert_eq!(mons[0].monitor.scale_xy(), (1.5, 1.5));
        assert_eq!(mons[1].monitor.logical, Rect::new(3840, 0, 1920, 1080));
        // A window on A, and one on B.
        assert_eq!(to_logical(&mons, Rect::new(300, 150, 1500, 900)), Rect::new(200, 100, 1000, 600));
        assert_eq!(to_logical(&mons, Rect::new(4000, 100, 800, 600)), Rect::new(4000, 100, 800, 600));
        // Back to the screenshot's pixels.
        assert_eq!(mons[0].monitor.logical_to_physical(&Rect::new(200, 100, 1000, 600)), Some(Rect::new(300, 150, 1500, 900)));
        assert_eq!(to_physical(&mons, Rect::new(200, 100, 1000, 600)), Rect::new(300, 150, 1500, 900));
        assert_eq!(to_physical(&mons, Rect::new(4000, 100, 800, 600)), Rect::new(4000, 100, 800, 600));
    }
}
