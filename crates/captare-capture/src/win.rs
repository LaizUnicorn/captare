//! Windows backend: GDI BitBlt capture per monitor at physical resolution with
//! per-monitor-v2 DPI awareness.
//!
//! Coordinates: Windows reports physical pixels (the process is per-monitor-v2 DPI
//! aware), while gpui places windows in logical units, each monitor's physical origin
//! and size divided by its scale (dpi / 96). Captare's "logical" rectangles follow gpui
//! so the overlay covers each monitor and window outlines line up at any display
//! scaling: monitors and windows are converted here, and captures still grab the
//! physical pixels.

use std::collections::HashMap;
use std::path::Path;
use std::sync::Once;

use anyhow::{anyhow, bail, Context, Result};
use captare_core::{Layout, Monitor, Rect};
use image::RgbaImage;
use windows::core::{BOOL, PCWSTR, PWSTR};
use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM, POINT, RECT};
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS};
use windows::Win32::Graphics::Gdi::{
    BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, EnumDisplayMonitors, GdiFlush, GetDC, GetDIBits,
    ClientToScreen, GetMonitorInfoW, ReleaseDC, SelectObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, CAPTUREBLT, DIB_RGB_COLORS, HDC,
    EnumDisplaySettingsW, DEVMODEW, ENUM_CURRENT_SETTINGS, HMONITOR, MONITORINFO, MONITORINFOEXW, SRCCOPY,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_MODE_ROTATION, DXGI_MODE_ROTATION_IDENTITY, DXGI_MODE_ROTATION_UNSPECIFIED};
use windows::Win32::System::Threading::{OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, VkKeyScanW, VK_CONTROL, VK_ESCAPE, VK_LBUTTON, VK_LWIN, VK_MENU, VK_PAUSE, VK_RWIN, VK_SCROLL, VK_SHIFT, VK_SNAPSHOT,
};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::{
    RemovePropW, SetWindowPos, HWND_TOPMOST, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
    DrawIconEx, EnumChildWindows, EnumWindows, GetAncestor, GetClassNameW, GetCursorInfo, GetCursorPos, GetForegroundWindow, GetWindowLongW,
    GetWindowTextLengthW, GetWindowTextW, GetWindowThreadProcessId, IsIconic, IsWindowVisible, WindowFromPoint, CURSORINFO, CURSOR_SHOWING,
    DI_NORMAL, GA_ROOT, GetIconInfo, HCURSOR, ICONINFO, GWL_EXSTYLE, SW_SHOWNORMAL, WS_EX_LAYERED, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT,
    GetClientRect, GetWindowRect, GWL_STYLE, WS_CAPTION, WS_EX_NOACTIVATE, WS_MAXIMIZE,
};

use crate::{Backend, MonitorShot, WindowInfo, WindowShot};

mod alpha;
mod border;
mod hdr;
mod layered;
mod mouse;
pub use alpha::window_with_alpha;
pub use border::{set_above, set_borderless, window_frame};
pub use mouse::{mark_mouse, marking_mouse};

static DPI: Once = Once::new();

fn ensure_dpi_awareness() {
    DPI.call_once(|| {
        // SAFETY: process-wide setting, called once before any window/DC queries.
        unsafe {
            // Refused when it is set already (by the manifest or gpui).
            if let Err(e) = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) {
                log::debug!("DPI awareness stays as it was set before: {e}");
            }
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
    /// Pixels per unit of Captare's logical space, see [`pixels_per_unit`].
    unit: f64,
    /// The part the taskbar and docked bars leave free, physical.
    work: Rect,
}

fn monitors() -> Vec<Monitor> {
    physical_monitors().into_iter().map(|m| m.monitor).collect()
}

/// Pixels per unit of Captare's logical space, for monitors with these scales. With one
/// scale for all of them it is that scale, as in gpui. With different ones the space is the
/// desktop's pixels: each monitor divided by its own scale would overlap its neighbour or
/// leave a gap, and an area across both could not be told.
fn pixels_per_unit(scales: impl IntoIterator<Item = f64>) -> f64 {
    let mut scales = scales.into_iter();
    let first = scales.next().unwrap_or(1.0);
    if scales.all(|s| s == first) { first } else { 1.0 }
}

/// The logical rectangle of a monitor at physical `r`.
fn monitor_logical(r: Rect, unit: f64) -> Rect {
    let f = |v: i32| (v as f64 / unit).round() as i32;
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
    let f = |v: i32| (v as f64 / m.unit).round() as i32;
    Rect::new(m.monitor.logical.x + f(r.x - m.physical.x), m.monitor.logical.y + f(r.y - m.physical.y), f(r.w), f(r.h))
}

/// The physical point `x`, `y` in Captare's logical coordinates.
fn point_to_logical(mons: &[Mon], x: i32, y: i32) -> (i32, i32) {
    match monitor_for(mons, Rect::new(x, y, 1, 1)) {
        Some(m) => crate::util::point_to_logical((x, y), m.physical, m.monitor.logical, m.unit),
        None => (x, y),
    }
}

/// Logical rectangle `r` in physical virtual-screen pixels (for gdigrab), by the
/// monitor holding its centre.
pub(crate) fn to_screen_pixels(r: Rect) -> Rect {
    to_physical(&physical_monitors(), r)
}

/// The unit of Captare's logical space now, in pixels. It changes when the monitors' scales
/// become different or the same.
pub fn logical_unit() -> f64 {
    ensure_dpi_awareness();
    physical_monitors().first().map_or(1.0, |m| m.unit)
}

/// The whole desktop in physical pixels.
pub(crate) fn virtual_screen() -> Rect {
    physical_monitors().iter().fold(Rect::default(), |acc, m| acc.union(&m.physical))
}

fn to_physical(mons: &[Mon], r: Rect) -> Rect {
    let (cx, cy) = (r.x + r.w / 2, r.y + r.h / 2);
    let Some(m) = mons.iter().find(|m| m.monitor.logical.contains(cx, cy)).or_else(|| mons.iter().find(|m| m.monitor.logical.intersect(&r).is_some())) else {
        return r;
    };
    // The edges, not the size: position and size rounded on their own can end a pixel past
    // the monitor. So can its last unit, which may not be a whole one.
    let l = m.monitor.logical;
    let x = |v: i32| m.physical.x + ((v - l.x) as f64 * m.unit).round() as i32;
    let y = |v: i32| m.physical.y + ((v - l.y) as f64 * m.unit).round() as i32;
    let p = Rect::new(x(r.x), y(r.y), x(r.right()) - x(r.x), y(r.bottom()) - y(r.y));
    let whole = r.intersect(&l) == Some(r);
    if whole { p.intersect(&m.physical).unwrap_or(p) } else { p }
}

fn friendly_monitor_names() -> HashMap<String, String> {
    use windows::Win32::Devices::Display::{
        DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME, DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME, DISPLAYCONFIG_DEVICE_INFO_HEADER, DISPLAYCONFIG_MODE_INFO, DISPLAYCONFIG_PATH_INFO,
        DISPLAYCONFIG_SOURCE_DEVICE_NAME, DISPLAYCONFIG_TARGET_DEVICE_NAME, DisplayConfigGetDeviceInfo, GetDisplayConfigBufferSizes, QDC_ONLY_ACTIVE_PATHS, QueryDisplayConfig,
    };
    let mut names = HashMap::new();
    // SAFETY: buffers use sizes returned by GetDisplayConfigBufferSizes; each header carries its struct size.
    unsafe {
        let (mut np, mut nm) = (0u32, 0u32);
        if GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut np, &mut nm).is_err() {
            return names;
        }
        let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); np as usize];
        let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); nm as usize];
        if QueryDisplayConfig(QDC_ONLY_ACTIVE_PATHS, &mut np, paths.as_mut_ptr(), &mut nm, modes.as_mut_ptr(), None).is_err() {
            return names;
        }
        for p in &paths[..(np as usize).min(paths.len())] {
            let mut src = DISPLAYCONFIG_SOURCE_DEVICE_NAME {
                header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
                    r#type: DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
                    size: std::mem::size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>() as u32,
                    adapterId: p.sourceInfo.adapterId,
                    id: p.sourceInfo.id,
                },
                ..Default::default()
            };
            if DisplayConfigGetDeviceInfo(&mut src.header) != 0 {
                continue;
            }
            let mut tgt = DISPLAYCONFIG_TARGET_DEVICE_NAME {
                header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
                    r#type: DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME,
                    size: std::mem::size_of::<DISPLAYCONFIG_TARGET_DEVICE_NAME>() as u32,
                    adapterId: p.targetInfo.adapterId,
                    id: p.targetInfo.id,
                },
                ..Default::default()
            };
            if DisplayConfigGetDeviceInfo(&mut tgt.header) != 0 {
                continue;
            }
            let gdi_len = src.viewGdiDeviceName.iter().position(|&c| c == 0).unwrap_or(src.viewGdiDeviceName.len());
            let gdi = String::from_utf16_lossy(&src.viewGdiDeviceName[..gdi_len]);
            let friendly_len = tgt.monitorFriendlyDeviceName.iter().position(|&c| c == 0).unwrap_or(tgt.monitorFriendlyDeviceName.len());
            let friendly = String::from_utf16_lossy(&tgt.monitorFriendlyDeviceName[..friendly_len]).trim().to_string();
            if !gdi.is_empty() && !friendly.is_empty() {
                names.insert(gdi, friendly);
            }
        }
    }
    names
}

fn physical_monitors() -> Vec<Mon> {
    let friendly_names = friendly_monitor_names();
    let mut handles: Vec<HMONITOR> = Vec::new();
    // SAFETY: callback only pushes into the Vec we pass by pointer.
    unsafe {
        if !EnumDisplayMonitors(None, None, Some(monitor_cb), LPARAM(&mut handles as *mut _ as isize)).as_bool() {
            log::warn!("Windows did not list the monitors");
        }
    }
    let mut mons: Vec<Mon> = handles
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
            let mut mode = DEVMODEW { dmSize: std::mem::size_of::<DEVMODEW>() as u16, ..Default::default() };
            // SAFETY: szDevice is NUL-terminated within its array; mode is a sized DEVMODEW.
            let hz = if unsafe { EnumDisplaySettingsW(PCWSTR(info.szDevice.as_ptr()), ENUM_CURRENT_SETTINGS, &mut mode) }.as_bool() { mode.dmDisplayFrequency } else { 0 };
            let description = friendly_names.get(&name).cloned().unwrap_or_else(|| name.trim_start_matches(r"\\.\").to_string());
            let monitor = Monitor {
                description,
                name,
                logical: monitor_logical(r, scale),
                physical_width: r.w.max(0) as u32,
                physical_height: r.h.max(0) as u32,
                scale,
                // 0 and 1 stand for the hardware's default rate, which Windows doesn't say.
                refresh_mhz: if hz > 1 { hz * 1000 } else { 0 },
                primary: info.monitorInfo.dwFlags & 1 != 0,
            };
            Some(Mon { monitor, physical: r, unit: scale, work: to_rect(&info.monitorInfo.rcWork) })
        })
        .collect();
    share_units(&mut mons);
    mons
}

/// Put all monitors in one logical space ([`pixels_per_unit`]).
fn share_units(mons: &mut [Mon]) {
    let unit = pixels_per_unit(mons.iter().map(|m| m.monitor.scale));
    for m in mons {
        m.unit = unit;
        m.monitor.logical = monitor_logical(m.physical, unit);
    }
}

/// The pixel of a cursor's picture that points, from its top left corner.
fn hotspot(cursor: HCURSOR) -> (i32, i32) {
    let mut info = ICONINFO::default();
    // SAFETY: an out-struct that lives for the call, whose two bitmaps are ours to delete.
    unsafe {
        if let Err(e) = GetIconInfo(cursor.into(), &mut info) {
            log::debug!("the cursor's hotspot is unknown: {e}");
            return (0, 0);
        }
        for b in [info.hbmMask, info.hbmColor] {
            if !b.is_invalid() {
                let _ = DeleteObject(b.into());
            }
        }
    }
    (info.xHotspot as i32, info.yHotspot as i32)
}

/// Where the top left corner of a cursor's picture goes in a capture of `area`, when it
/// points at `pointer`.
fn cursor_corner(pointer: (i32, i32), hotspot: (i32, i32), area: Rect) -> (i32, i32) {
    (pointer.0 - hotspot.0 - area.x, pointer.1 - hotspot.1 - area.y)
}

/// BitBlt a virtual-screen rectangle into an RGBA image.
fn grab(r: Rect, cursor: bool) -> Result<RgbaImage> {
    let mut img = blit(r)?;
    hdr::correct(&mut img, r);
    if cursor {
        draw_cursor(&mut img, r);
    }
    Ok(img)
}

/// Draw the pointer, when it is shown, into `img`, the screen's area `r`.
fn draw_cursor(img: &mut RgbaImage, r: Rect) {
    let mut ci = CURSORINFO { cbSize: std::mem::size_of::<CURSORINFO>() as u32, ..Default::default() };
    // SAFETY: valid out pointer with its size set.
    match unsafe { GetCursorInfo(&mut ci) } {
        Ok(()) if ci.flags == CURSOR_SHOWING => {}
        Ok(()) => return log::debug!("the cursor is hidden now: not in the capture"),
        Err(e) => return log::warn!("the cursor is missing in the capture: {e}"),
    }
    let (x, y) = cursor_corner((ci.ptScreenPos.x, ci.ptScreenPos.y), hotspot(ci.hCursor), r);
    // Room for the largest pointers; only this part of the picture is touched.
    const ROOM: i32 = 512;
    let Some(part) = Rect::new(x, y, ROOM, ROOM).intersect(&Rect::new(0, 0, img.width() as i32, img.height() as i32)) else { return };
    let bi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER { biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32, biWidth: part.w, biHeight: -part.h, biPlanes: 1, biBitCount: 32, biCompression: BI_RGB.0, ..Default::default() },
        ..Default::default()
    };
    // SAFETY: the bitmap's memory holds `part` and lives until it is deleted below.
    unsafe {
        let dc = CreateCompatibleDC(None);
        let mut bits = std::ptr::null_mut();
        match CreateDIBSection(Some(dc), &bi, DIB_RGB_COLORS, &mut bits, None, 0) {
            Ok(bmp) if !bits.is_null() => {
                let px = std::slice::from_raw_parts_mut(bits.cast::<[u8; 4]>(), part.w as usize * part.h as usize);
                let at = |i: usize| (part.x as u32 + i as u32 % part.w as u32, part.y as u32 + i as u32 / part.w as u32);
                for (i, p) in px.iter_mut().enumerate() {
                    let (x, y) = at(i);
                    let [r, g, b, a] = img.get_pixel(x, y).0;
                    *p = [b, g, r, a];
                }
                let old = SelectObject(dc, bmp.into());
                if let Err(e) = DrawIconEx(dc, x - part.x, y - part.y, ci.hCursor.into(), 0, 0, 0, None, DI_NORMAL) {
                    log::warn!("the cursor could not be drawn into the capture: {e}");
                }
                let _ = GdiFlush();
                for (i, p) in px.iter().enumerate() {
                    let (x, y) = at(i);
                    img.put_pixel(x, y, image::Rgba([p[2], p[1], p[0], 255]));
                }
                SelectObject(dc, old);
                let _ = DeleteObject(bmp.into());
            }
            _ => log::warn!("the cursor is missing in the capture: no bitmap to draw it on"),
        }
        let _ = DeleteDC(dc);
    }
}

/// The screen's area `r` as GDI gives it.
fn blit(r: Rect) -> Result<RgbaImage> {
    if r.is_empty() || r.w > 32768 || r.h > 32768 {
        bail!("invalid capture rectangle ({})", crate::util::rect_text(&r));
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
        let blt = BitBlt(mem, 0, 0, r.w, r.h, Some(screen), r.x, r.y, SRCCOPY | CAPTUREBLT);
        if let Err(e) = &blt {
            log::debug!("BitBlt of {} failed: {e}", crate::util::rect_text(&r));
        }
        let ok = blt.is_ok();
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
        if ok && lines == 0 {
            log::debug!("GetDIBits of {} gave no lines", crate::util::rect_text(&r));
        }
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

/// Window classes never offered (ShareX's list): the NVIDIA GeForce overlay.
const IGNORED_CLASSES: &[&str] = &["CEF-OSC-WIDGET"];

/// A window's details, with `logical` still in physical pixels (see [`to_logical`]).
/// The rules follow ShareX (`WindowsRectangleList`): visible, not cloaked, not a
/// non-activatable tool window (tiling-manager overlays, system helpers); untitled windows
/// (menus, popups, games) count too. Captare also skips click-through overlays, which
/// are never what the pointer means to pick.
fn window_info(hwnd: HWND, active: HWND, names: &mut HashMap<u32, String>) -> Option<WindowInfo> {
    // SAFETY: read-only window queries on a handle from EnumWindows/WindowFromPoint.
    unsafe {
        if !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() {
            return None;
        }
        let ex = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
        let class = class_name(hwnd);
        let taskbar = is_taskbar(&class);
        let tool = ex & WS_EX_TOOLWINDOW.0 != 0 && ex & WS_EX_NOACTIVATE.0 != 0;
        if (tool && !taskbar) || is_click_through(ex) || IGNORED_CLASSES.iter().any(|c| class.eq_ignore_ascii_case(c)) {
            return None;
        }
        let mut cloaked: u32 = 0;
        let _ = DwmGetWindowAttribute(hwnd, DWMWA_CLOAKED, &mut cloaked as *mut _ as *mut _, 4);
        if cloaked != 0 {
            return None;
        }
        // The visible frame (without the invisible resize borders); the window rectangle
        // where DWM doesn't say.
        let mut rc = RECT::default();
        if DwmGetWindowAttribute(hwnd, DWMWA_EXTENDED_FRAME_BOUNDS, &mut rc as *mut _ as *mut _, std::mem::size_of::<RECT>() as u32).is_err() {
            GetWindowRect(hwnd, &mut rc).ok()?;
        }
        let r = to_rect(&rc);
        if r.is_empty() {
            return None;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        let app = names.entry(pid).or_insert_with(|| process_name(pid)).clone();
        let mut title = window_text(hwnd);
        if title.is_empty() {
            title = if taskbar { "Taskbar".into() } else { app.clone() };
        }
        Some(WindowInfo {
            id: format!("{:#x}", hwnd.0 as usize),
            title,
            app_id: app,
            logical: r,
            pid: (pid != 0).then_some(pid),
            active: hwnd == active,
            part: false,
        })
    }
}

/// The window's client area (without its title bar and borders) in physical pixels,
/// when it differs from the window by more than a thin border, as ShareX offers it.
fn client_area(hwnd: HWND, window: Rect) -> Option<Rect> {
    // SAFETY: read-only queries on a live top-level window handle.
    let r = unsafe {
        let mut rc = RECT::default();
        GetClientRect(hwnd, &mut rc).ok()?;
        let mut p = POINT { x: 0, y: 0 };
        if !ClientToScreen(hwnd, &mut p).as_bool() {
            return None;
        }
        Rect::new(p.x, p.y, rc.right - rc.left, rc.bottom - rc.top)
    };
    let r = r.intersect(&window)?;
    crate::util::is_content_area(r, window).then_some(r)
}

unsafe extern "system" fn enum_cb(hwnd: HWND, data: LPARAM) -> BOOL {
    // SAFETY: `data` points at the Vec owned by `windows_list`.
    let list = unsafe { &mut *(data.0 as *mut Vec<HWND>) };
    list.push(hwnd);
    BOOL(1)
}

/// Windows top-down in z-order, each preceded by its client area (`part`) where that
/// differs, so the overlay snaps to the content first and to the whole window over the
/// title bar. A client area hidden whole by a window above it is left out.
fn windows_list(mons: &[Mon]) -> Vec<WindowInfo> {
    let mut hwnds: Vec<HWND> = Vec::new();
    // SAFETY: callback only pushes handles; EnumWindows enumerates top-down in z-order.
    unsafe {
        if let Err(e) = EnumWindows(Some(enum_cb), LPARAM(&mut hwnds as *mut _ as isize)) {
            log::warn!("Windows did not list every window: {e}");
        }
    }
    let found = hwnds.len();
    let active = unsafe { GetForegroundWindow() };
    let mut names = HashMap::new();
    let mut out: Vec<WindowInfo> = Vec::new();
    for h in hwnds {
        let Some(w) = window_info(h, active, &mut names) else { continue };
        if let Some(c) = client_area(h, w.logical)
            && !out.iter().any(|o| !o.part && o.logical.intersect(&c) == Some(c))
        {
            out.push(WindowInfo { logical: c, part: true, ..w.clone() });
        }
        out.push(w);
    }
    log::debug!("{found} top-level window(s), {} of them can be picked", out.iter().filter(|w| !w.part).count());
    for w in &mut out {
        w.logical = to_logical(mons, w.logical);
    }
    out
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
        let info = window_info(active, active, &mut HashMap::new()).ok_or_else(|| anyhow!("no capturable foreground window"))?;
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
        let info = window_info(hwnd, hwnd, &mut HashMap::new()).ok_or_else(|| anyhow!("no capturable window under the pointer"))?;
        window_shot(info, show_cursor)
    }

    fn windows(&self) -> Result<Vec<WindowInfo>> {
        Ok(windows_list(&physical_monitors()))
    }

    fn cursor_position(&self) -> Option<(i32, i32)> {
        let mut p = POINT::default();
        unsafe { GetCursorPos(&mut p) }.ok()?;
        Some(point_to_logical(&physical_monitors(), p.x, p.y))
    }
}

/// Scroll the window under the middle of `area` (logical) by `notches` wheel steps
/// (positive: down), or as many keys or pages. Only the real wheel moves the pointer (over the
/// area, and back); keys go to the window once it is the active one.
pub fn scroll_area(area: Rect, notches: i32, with: crate::ScrollMethod) -> Result<()> {
    use crate::ScrollMethod as M;
    use windows::Win32::UI::Input::KeyboardAndMouse::{INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBD_EVENT_FLAGS, KEYBDINPUT, KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, MOUSEEVENTF_WHEEL, MOUSEINPUT, SendInput, VIRTUAL_KEY, VK_DOWN, VK_NEXT, VK_PRIOR, VK_UP};
    use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, SB_LINEDOWN, SB_LINEUP, SetCursorPos, WM_MOUSEWHEEL, WM_VSCROLL};
    let c = to_physical(&physical_monitors(), Rect::new(area.x + area.w / 2, area.y + area.h / 2, 1, 1));
    let p = POINT { x: c.x, y: c.y };
    let delta = -120 * notches.clamp(-50, 50);
    // SAFETY: well-formed INPUTs.
    let send = |inputs: &[INPUT]| unsafe { SendInput(inputs, std::mem::size_of::<INPUT>() as i32) } as usize == inputs.len();
    if with == M::RealWheel {
        let mut old = POINT::default();
        unsafe { GetCursorPos(&mut old) }.context("GetCursorPos")?;
        unsafe { SetCursorPos(p.x, p.y) }.context("SetCursorPos")?;
        let input = INPUT { r#type: INPUT_MOUSE, Anonymous: INPUT_0 { mi: MOUSEINPUT { mouseData: delta as u32, dwFlags: MOUSEEVENTF_WHEEL, ..Default::default() } } };
        let sent = send(&[input]);
        log::debug!("scrolling by {notches} at {},{} with the real wheel", p.x, p.y);
        std::thread::sleep(std::time::Duration::from_millis(30));
        let _ = unsafe { SetCursorPos(old.x, old.y) };
        if !sent {
            bail!("the system refused the mouse wheel input");
        }
        return Ok(());
    }
    // SAFETY: a point query and a posted message with plain integer parameters.
    let hwnd = unsafe { WindowFromPoint(p) };
    if hwnd.0.is_null() {
        bail!("no window under the area");
    }
    log::debug!("scrolling by {notches} at {},{} with {with:?}, window {:#x} ({})", p.x, p.y, hwnd.0 as usize, class_name(hwnd));
    match with {
        M::ArrowDown | M::PageDown => {
            // Keys go wherever the focus is: only when that is the window under the area.
            let root = unsafe { GetAncestor(hwnd, GA_ROOT) };
            if unsafe { GetForegroundWindow() } != root {
                activate_window(&format!("{:#x}", root.0 as usize));
                std::thread::sleep(std::time::Duration::from_millis(60));
                if unsafe { GetForegroundWindow() } != root {
                    bail!("the window can't be made the active one, so keys don't reach it");
                }
            }
            let (key, times) = match (with, notches > 0) {
                (M::PageDown, down) => (if down { VK_NEXT } else { VK_PRIOR }, 1),
                // A wheel step is three lines.
                (_, down) => (if down { VK_DOWN } else { VK_UP }, 3 * notches.abs().min(50)),
            };
            let press = |key: VIRTUAL_KEY, up: KEYBD_EVENT_FLAGS| INPUT { r#type: INPUT_KEYBOARD, Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: key, dwFlags: KEYEVENTF_EXTENDEDKEY | up, ..Default::default() } } };
            let keys: Vec<INPUT> = (0..times).flat_map(|_| [press(key, KEYBD_EVENT_FLAGS(0)), press(key, KEYEVENTF_KEYUP)]).collect();
            if !send(&keys) {
                bail!("the system refused the keys");
            }
        }
        M::ScrollBar => {
            let line = if notches > 0 { SB_LINEDOWN } else { SB_LINEUP };
            for _ in 0..3 * notches.abs().min(50) {
                unsafe { PostMessageW(Some(hwnd), WM_VSCROLL, windows::Win32::Foundation::WPARAM(line.0 as usize), LPARAM(0)) }.context("posting the scroll message")?;
            }
        }
        M::Wheel | M::RealWheel => {
            let wparam = windows::Win32::Foundation::WPARAM((delta as i16 as u16 as usize) << 16);
            let lparam = LPARAM(((p.y as i16 as u16 as isize) << 16) | (p.x as i16 as u16 as isize));
            unsafe { PostMessageW(Some(hwnd), WM_MOUSEWHEEL, wparam, lparam) }.context("posting the wheel message")?;
        }
    }
    Ok(())
}

/// What the program itself tells about the parts of `hwnd` (UI Automation), in physical pixels.
fn controls_of(hwnd: HWND) -> windows::core::Result<Vec<Rect>> {
    use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize};
    use windows::Win32::UI::Accessibility::{CUIAutomation8, IUIAutomation2, IUIAutomationElement, TreeScope_Subtree, UIA_BoundingRectanglePropertyId, UIA_IsOffscreenPropertyId};
    /// More than anyone could point at.
    const MOST: usize = 5000;
    fn walk(e: &IUIAutomationElement, out: &mut Vec<Rect>) {
        // SAFETY: reads only what was fetched with the element.
        unsafe {
            if e.CachedIsOffscreen().is_ok_and(|b| b.as_bool()) || out.len() >= MOST {
                return;
            }
            if let Ok(r) = e.CachedBoundingRectangle() {
                out.push(to_rect(&r));
            }
            if let Ok(all) = e.GetCachedChildren() {
                for i in 0..all.Length().unwrap_or(0) {
                    if let Ok(c) = all.GetElement(i) {
                        walk(&c, out);
                    }
                }
            }
        }
    }
    // SAFETY: COM for this thread, balanced below; every object is gone by then.
    unsafe {
        let ours = CoInitializeEx(None, COINIT_MULTITHREADED).is_ok();
        let found = (|| {
            let uia: IUIAutomation2 = CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER)?;
            uia.SetConnectionTimeout(500)?;
            uia.SetTransactionTimeout(2000)?;
            let cache = uia.CreateCacheRequest()?;
            cache.AddProperty(UIA_BoundingRectanglePropertyId)?;
            cache.AddProperty(UIA_IsOffscreenPropertyId)?;
            cache.SetTreeScope(TreeScope_Subtree)?;
            cache.SetTreeFilter(&uia.ControlViewCondition()?)?;
            let root = uia.ElementFromHandleBuildCache(hwnd, &cache)?;
            let mut out = Vec::new();
            walk(&root, &mut out);
            Ok(out)
        })();
        if ours {
            CoUninitialize();
        }
        found
    }
}

/// See the other systems' version in `lib.rs`.
pub fn window_parts(id: &str, controls: bool) -> Vec<Rect> {
    let Some(hwnd) = usize::from_str_radix(id.trim_start_matches("0x"), 16).ok().map(|h| HWND(h as *mut _)) else { return Vec::new() };
    let t = std::time::Instant::now();
    let mut all = Vec::new();
    let mut children: Vec<HWND> = Vec::new();
    // SAFETY: the callback only pushes handles; the queries fail on windows closed meanwhile.
    unsafe {
        let _ = EnumChildWindows(Some(hwnd), Some(enum_cb), LPARAM(&mut children as *mut _ as isize));
        for c in children {
            let mut r = RECT::default();
            if IsWindowVisible(c).as_bool() && GetWindowRect(c, &mut r).is_ok() {
                all.push(to_rect(&r));
            }
        }
    }
    if controls {
        // On a thread of its own: COM's mode belongs to the thread.
        let h = hwnd.0 as usize;
        match std::thread::spawn(move || controls_of(HWND(h as *mut _))).join() {
            Ok(Ok(found)) => all.extend(found),
            Ok(Err(e)) => log::debug!("window {id} doesn't tell its controls: {e}"),
            Err(_) => {}
        }
    }
    let mut r = RECT::default();
    if unsafe { GetWindowRect(hwnd, &mut r) }.is_err() {
        return Vec::new();
    }
    let parts = snap_parts(all, to_rect(&r));
    log::debug!("window {id}: {} parts to snap to, {} ms", parts.len(), t.elapsed().as_millis());
    let mons = physical_monitors();
    parts.into_iter().map(|r| to_logical(&mons, r)).collect()
}

/// The parts worth snapping to: seen inside `window`, not too small to mean, each once, the
/// smallest first.
fn snap_parts(all: Vec<Rect>, window: Rect) -> Vec<Rect> {
    let mut v: Vec<Rect> = all.into_iter().filter_map(|r| r.intersect(&window)).filter(|r| r.w >= 8 && r.h >= 8 && *r != window).collect();
    v.sort_by_key(|r| (r.w as i64 * r.h as i64, r.x, r.y, r.w));
    v.dedup();
    v
}

/// The pointer in Captare's logical coordinates (no capturer needed; cheap).
pub fn cursor_logical() -> Option<(i32, i32)> {
    let mut p = POINT::default();
    unsafe { GetCursorPos(&mut p) }.ok()?;
    Some(point_to_logical(&physical_monitors(), p.x, p.y))
}

/// Grab a window at its physical rectangle (`info.logical` as `window_info` returns it)
/// and report it in logical coordinates.
fn window_shot(mut info: WindowInfo, show_cursor: bool) -> Result<WindowShot> {
    let mons = physical_monitors();
    let physical = info.logical;
    // Pixels per logical unit: with differently scaled monitors a unit is a pixel.
    let scale = monitor_for(&mons, physical).map(|m| m.unit).unwrap_or(1.0);
    // Outside the desktop there is nothing to grab but black.
    let desktop = mons.iter().fold(Rect::default(), |acc, m| acc.union(&m.physical));
    let visible = physical.intersect(&desktop).ok_or_else(|| anyhow!("the window is not on any monitor"))?;
    let image = grab(visible, show_cursor)?;
    info.logical = to_logical(&mons, physical);
    Ok(WindowShot { image, info: Some(info), scale })
}

/// The key that types `symbol` on the current keyboard layout, as an accelerator key name
/// (`"equal"`, `"bracketleft"`, a digit or a letter), and whether Shift is needed for it.
/// The shortcut recorder gets the typed symbol (`"+"`) for Shift with a symbol key.
pub fn key_for_symbol(symbol: char) -> Option<(String, bool)> {
    let mut units = [0u16; 2];
    let [unit] = symbol.encode_utf16(&mut units) else { return None };
    let scan = unsafe { VkKeyScanW(*unit) };
    if scan == -1 {
        return None;
    }
    let (vk, state) = ((scan as u16 & 0xff) as u8, (scan as u16 >> 8) as u8);
    // Ctrl or Alt (AltGr) needed: no plain key types it.
    if state & 0b110 != 0 {
        return None;
    }
    let name = match vk {
        b'0'..=b'9' => (vk as char).to_string(),
        b'A'..=b'Z' => (vk as char).to_ascii_lowercase().to_string(),
        0xBB => "equal".into(),
        0xBD => "minus".into(),
        0xBC => "comma".into(),
        0xBE => "period".into(),
        0xBF => "slash".into(),
        0xDC => "backslash".into(),
        0xBA => "semicolon".into(),
        0xDE => "apostrophe".into(),
        0xC0 => "grave".into(),
        0xDB => "bracketleft".into(),
        0xDD => "bracketright".into(),
        _ => return None,
    };
    Some((name, state & 1 != 0))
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
///
/// It also lines the window's drawing area up with its monitor: gpui gives pop-up
/// windows an implicit frame and places them so the drawing area starts a few pixels
/// above the monitor (4 px at 100 %), which shifted the frozen screen up, left the bottom
/// rows unselectable and offset selections.
pub fn raise_overlay(hwnd: isize) {
    place(HWND(hwnd as *mut _), None, true);
}

/// Where a window must go for its drawing area to cover `target`, given where the window
/// and its drawing area are now.
fn window_for(window: Rect, drawing: Rect, target: Rect) -> Rect {
    Rect::new(target.x - (drawing.x - window.x), target.y - (drawing.y - window.y), target.w + window.w - drawing.w, target.h + window.h - drawing.h)
}

/// [`raise_overlay`], with the drawing area over `area` (physical pixels) instead of at its
/// monitor's corner. Without `raise` it stays behind the windows that are in front of it.
fn place(hwnd: HWND, area: Option<Rect>, raise: bool) {
    use windows::Win32::Graphics::Gdi::{MonitorFromWindow, MONITOR_DEFAULTTONEAREST};
    use windows::Win32::UI::WindowsAndMessaging::{GetClientRect, SWP_NOZORDER};
    let name = wide("NonRudeHWND");
    // SAFETY: a valid window handle of this process, a NUL-terminated name and
    // out-structs that live for the calls.
    unsafe {
        let _ = RemovePropW(hwnd, PCWSTR(name.as_ptr()));
        let mut flags = SWP_NOSIZE | SWP_NOACTIVATE;
        let (mut x, mut y, mut w, mut h) = (0, 0, 0, 0);
        let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        let (mut win, mut client, mut origin) = (RECT::default(), RECT::default(), POINT::default());
        let mon = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        let placed = GetWindowRect(hwnd, &mut win).is_ok() && ClientToScreen(hwnd, &mut origin).as_bool();
        if let Some(area) = area {
            if placed && GetClientRect(hwnd, &mut client).is_ok() {
                let r = window_for(to_rect(&win), Rect::new(origin.x, origin.y, client.right, client.bottom), area);
                (x, y, w, h) = (r.x, r.y, r.w, r.h);
                flags = SWP_NOACTIVATE;
            } else {
                flags |= SWP_NOMOVE;
            }
        } else if placed && GetMonitorInfoW(mon, &mut mi).as_bool() && GetClientRect(hwnd, &mut client).is_ok() {
            let target = to_rect(&mi.rcMonitor);
            let r = window_for(to_rect(&win), Rect::new(origin.x, origin.y, client.right, client.bottom), target);
            (x, y, w, h) = (r.x, r.y, r.w, r.h);
            // A pixel off from rounding, or a size meant for another monitor's scaling.
            if (client.right, client.bottom) != (target.w, target.h) {
                flags = SWP_NOACTIVATE;
            }
        } else {
            flags |= SWP_NOMOVE;
        }
        if !raise {
            flags |= SWP_NOZORDER;
        }
        if let Err(e) = SetWindowPos(hwnd, Some(HWND_TOPMOST), x, y, w, h, flags) {
            log::warn!("an overlay window could not be put in front: {e}");
        }
    }
    plain_window(hwnd.0 as isize);
}

/// Only what the window (`hwnd`, a raw window handle) draws itself: Windows 11 draws a 1 px
/// border over the top row of borderless windows and rounds their corners, and neither
/// belongs on a screen overlay or a bar with its own shape. (Earlier versions ignore both.)
fn plain_window(hwnd: isize) {
    use windows::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWINDOWATTRIBUTE};
    const DWMWA_WINDOW_CORNER_PREFERENCE: DWMWINDOWATTRIBUTE = DWMWINDOWATTRIBUTE(33);
    const DWMWA_BORDER_COLOR: DWMWINDOWATTRIBUTE = DWMWINDOWATTRIBUTE(34);
    let (do_not_round, no_color) = (1u32, 0xFFFF_FFFEu32);
    let hwnd = HWND(hwnd as *mut _);
    // SAFETY: attribute changes on a window handle of this process, from values that outlive
    // the calls.
    unsafe {
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_WINDOW_CORNER_PREFERENCE, &do_not_round as *const u32 as *const _, 4);
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_BORDER_COLOR, &no_color as *const u32 as *const _, 4);
    }
}

/// Take the frame off a bar that draws its own shape on a see-through window (`hwnd`, a raw
/// window handle); what it draws keeps its place and size. Under a see-through window
/// Windows otherwise shows a line of the frame along the top. Not while gpui is borrowed:
/// the window gets its messages during the call.
pub fn frameless_window(hwnd: isize) {
    use windows::Win32::UI::WindowsAndMessaging::{GetClientRect, SWP_FRAMECHANGED, SWP_NOZORDER, SetWindowLongW, WS_THICKFRAME};
    plain_window(hwnd);
    let hwnd = HWND(hwnd as *mut _);
    // SAFETY: style and position changes on a window handle of this process, with
    // out-structs that live for the calls.
    unsafe {
        let (mut client, mut origin) = (RECT::default(), POINT::default());
        if GetClientRect(hwnd, &mut client).is_err() || !ClientToScreen(hwnd, &mut origin).as_bool() {
            return;
        }
        let style = GetWindowLongW(hwnd, GWL_STYLE) as u32;
        SetWindowLongW(hwnd, GWL_STYLE, (style & !(WS_CAPTION.0 | WS_THICKFRAME.0)) as i32);
        if let Err(e) = SetWindowPos(hwnd, None, origin.x, origin.y, client.right, client.bottom, SWP_FRAMECHANGED | SWP_NOACTIVATE | SWP_NOZORDER) {
            log::debug!("a bar keeps its window frame: {e}");
        }
    }
}

/// A full-screen program (game, video, presentation) is in front. A window that opens by
/// itself then should not take the focus.
pub fn fullscreen_in_front() -> bool {
    use windows::Win32::UI::WindowsAndMessaging::GetShellWindow;
    // SAFETY: out-structs that live for the calls; window handles are only queried.
    unsafe {
        let fg = GetForegroundWindow();
        if fg.0.is_null() || fg == GetShellWindow() {
            return false;
        }
        let mut class = [0u16; 64];
        let n = GetClassNameW(fg, &mut class) as usize;
        let class = String::from_utf16_lossy(&class[..n]);
        // The desktop itself fills the screen too.
        if class == "Progman" || class == "WorkerW" {
            return false;
        }
        let style = GetWindowLongW(fg, GWL_STYLE) as u32;
        let mut r = RECT::default();
        let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        let mon = windows::Win32::Graphics::Gdi::MonitorFromWindow(fg, windows::Win32::Graphics::Gdi::MONITOR_DEFAULTTONEAREST);
        GetWindowRect(fg, &mut r).is_ok()
            && GetMonitorInfoW(mon, &mut mi).as_bool()
            && is_fullscreen(to_rect(&r), to_rect(&mi.rcMonitor), style)
    }
}

/// Whether a window at `r` with this style is a full-screen program on `monitor`. One that
/// is only maximized covers a monitor without a (visible) taskbar too, but keeps its title
/// bar's style, also when it draws the title bar itself.
fn is_fullscreen(r: Rect, monitor: Rect, style: u32) -> bool {
    let maximized = style & WS_MAXIMIZE.0 != 0 && style & WS_CAPTION.0 == WS_CAPTION.0;
    !maximized && r.intersect(&monitor) == Some(monitor)
}

/// A monitor's free area, to place a window in.
pub struct WorkArea {
    /// Without the taskbar, in the window's own units (the monitor's pixels by its scale).
    pub area: Rect,
    pub monitor: Monitor,
    /// The pointer is on this monitor.
    pub pointer: bool,
}

/// Each monitor's work area (without the taskbar).
pub fn work_areas() -> Vec<WorkArea> {
    let mut p = POINT::default();
    let pointer = unsafe { GetCursorPos(&mut p) }.is_ok();
    physical_monitors()
        .into_iter()
        .map(|m| WorkArea { area: monitor_logical(m.work, m.monitor.scale.max(0.1)), pointer: pointer && m.physical.contains(p.x, p.y), monitor: m.monitor })
        .collect()
}

/// Make a window a notification pop-up: above other windows, never taking the focus
/// (clicks still reach it), and out of the taskbar.
pub fn toast_window(hwnd: isize) {
    use windows::Win32::UI::WindowsAndMessaging::SetWindowLongW;
    let hwnd = HWND(hwnd as *mut _);
    // SAFETY: style changes on a valid window handle of this process.
    unsafe {
        let ex = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
        SetWindowLongW(hwnd, GWL_EXSTYLE, (ex | WS_EX_NOACTIVATE.0 | WS_EX_TOOLWINDOW.0) as i32);
        let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
    }
}

/// Move a window of this process by `dx`, `dy` and make it `w`×`h` (pixels).
pub fn move_and_size(hwnd: isize, dx: i32, dy: i32, w: i32, h: i32) {
    let hwnd = HWND(hwnd as *mut _);
    let mut r = RECT::default();
    // SAFETY: a valid out pointer, then a size change on a window handle of this process.
    unsafe {
        if GetWindowRect(hwnd, &mut r).is_ok() {
            let _ = SetWindowPos(hwnd, None, r.left + dx, r.top + dy, w, h, windows::Win32::UI::WindowsAndMessaging::SWP_NOZORDER | SWP_NOACTIVATE);
        }
    }
}

/// Keep a window of this process above the others, or no longer.
pub fn set_topmost(hwnd: isize, on: bool) {
    use windows::Win32::UI::WindowsAndMessaging::HWND_NOTOPMOST;
    // SAFETY: a z-order change on a window handle of this process.
    unsafe {
        let _ = SetWindowPos(HWND(hwnd as *mut _), Some(if on { HWND_TOPMOST } else { HWND_NOTOPMOST }), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
    }
}

/// The window in front now (a raw handle; 0 for none).
pub fn foreground_window() -> isize {
    // SAFETY: no arguments; only reads which window is in front.
    unsafe { GetForegroundWindow().0 as isize }
}

/// Whether `hwnd` is one of this process's windows.
pub(crate) fn is_own_window(hwnd: isize) -> bool {
    let mut pid = 0;
    // SAFETY: only asks who owns the window; a handle that is no window answers nobody.
    hwnd != 0 && unsafe { GetWindowThreadProcessId(HWND(hwnd as *mut _), Some(&mut pid)) } != 0 && pid == std::process::id()
}

/// Bring a window of this process to the front and give it the focus, even when it
/// opened without user input (after an update), where Windows would only flash its
/// taskbar button.
pub fn force_foreground(hwnd: isize) {
    use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
    use windows::Win32::UI::WindowsAndMessaging::{BringWindowToTop, SetForegroundWindow, ShowWindow, SW_RESTORE, SW_SHOW};
    let hwnd = HWND(hwnd as *mut _);
    // SAFETY: a valid window of this process; the input queues are attached only for
    // the calls and detached again.
    unsafe {
        let fg = GetForegroundWindow();
        let fg_thread = if fg.0.is_null() { 0 } else { GetWindowThreadProcessId(fg, None) };
        let me = GetCurrentThreadId();
        let attached = fg_thread != 0 && fg_thread != me && AttachThreadInput(me, fg_thread, true).as_bool();
        let _ = ShowWindow(hwnd, if IsIconic(hwnd).as_bool() { SW_RESTORE } else { SW_SHOW });
        let _ = BringWindowToTop(hwnd);
        let done = SetForegroundWindow(hwnd).as_bool();
        if attached {
            let _ = AttachThreadInput(me, fg_thread, false);
        }
        if !done {
            log::debug!("Windows did not give a window the focus");
            // Then at least above the others, where the user sees it.
            if is_own_window(hwnd.0 as isize) && GetWindowLongW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_TOPMOST.0 == 0 {
                set_topmost(hwnd.0 as isize, true);
                set_topmost(hwnd.0 as isize, false);
            }
        }
    }
}

/// The entry of an output in [`dxgi_outputs`]: empty when Desktop Duplication can't be used
/// for it. On a turned monitor its pictures are not turned, so an area would be cut from
/// another place.
fn duplicable(r: Rect, attached: bool, rotation: DXGI_MODE_ROTATION) -> Rect {
    let upright = rotation == DXGI_MODE_ROTATION_IDENTITY || rotation == DXGI_MODE_ROTATION_UNSPECIFIED;
    if attached && upright { r } else { Rect::default() }
}

/// The desktop rectangles (physical virtual-screen pixels) of the outputs of the first
/// graphics adapter, in DXGI order: captare-media's `--output-index` (as ffmpeg's `ddagrab` `output_idx`) numbers them this
/// way on the default device.
pub(crate) fn dxgi_outputs() -> Vec<Rect> {
    use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIFactory1};
    let mut v = Vec::new();
    // SAFETY: plain DXGI enumeration; every interface is released when dropped.
    unsafe {
        let factory = match CreateDXGIFactory1::<IDXGIFactory1>() {
            Ok(f) => f,
            Err(e) => {
                log::warn!("DXGI is not available, so neither is Desktop Duplication: {e}");
                return v;
            }
        };
        let adapter = match factory.EnumAdapters1(0) {
            Ok(a) => a,
            Err(e) => {
                log::warn!("no graphics adapter for Desktop Duplication: {e}");
                return v;
            }
        };
        let mut i = 0;
        while let Ok(output) = adapter.EnumOutputs(i) {
            i += 1;
            let Ok(d) = output.GetDesc() else {
                v.push(Rect::new(0, 0, 0, 0));
                continue;
            };
            v.push(duplicable(to_rect(&d.DesktopCoordinates), d.AttachedToDesktop.as_bool(), d.Rotation));
        }
    }
    log::debug!("outputs of the first graphics adapter: {}", v.iter().map(crate::util::rect_text).collect::<Vec<_>>().join("; "));
    v
}

/// Leave a window (`hwnd`, a raw window handle) out of every screenshot and recording;
/// it stays visible and usable on screen (the recording bar).
pub fn exclude_from_capture(hwnd: isize) {
    use windows::Win32::UI::WindowsAndMessaging::{SetWindowDisplayAffinity, WDA_EXCLUDEFROMCAPTURE};
    // SAFETY: an attribute change on a valid window handle of this process.
    unsafe {
        if let Err(e) = SetWindowDisplayAffinity(HWND(hwnd as *mut _), WDA_EXCLUDEFROMCAPTURE) {
            log::warn!("cannot hide a window from capture: {e}");
        }
    }
}

/// Make a window (`hwnd`, a raw window handle) a passive overlay for the capture
/// animation: above everything ([`raise_overlay`]), click-through, never activated, and
/// (with `hide_from_capture`) left out of every screenshot and recording, so a capture
/// taken while it fades doesn't contain it.
pub fn passive_overlay(hwnd: isize, hide_from_capture: bool) {
    raise_overlay(hwnd);
    make_passive(HWND(hwnd as *mut _), hide_from_capture);
}

/// Make a window (`hwnd`, a raw window handle) the frame around `region` (logical),
/// `border` window pixels wide and outside it (inside where it ends at the edge of the screen):
/// passive as in [`passive_overlay`], and left
/// out of captures.
pub fn passive_frame(hwnd: isize, region: Rect, border: f32) {
    let hwnd = HWND(hwnd as *mut _);
    place(hwnd, Some(frame_around(&physical_monitors(), region, border)), true);
    make_passive(hwnd, true);
}

/// Move and resize an existing recording frame window around logical `region`. The recording bar
/// and the webcam stay in front of it: it takes the mouse, and they couldn't be clicked behind it.
pub fn set_frame_rect(hwnd: isize, region: Rect, border: f32) {
    let hwnd = HWND(hwnd as *mut _);
    place(hwnd, Some(frame_around(&physical_monitors(), region, border)), false);
}

/// Toggle whether a recording frame window receives mouse events (`interactive = true` during
/// pre-recording so the region can be moved/resized; `false` once recording starts).
pub fn set_frame_interactive(hwnd: isize, interactive: bool) {
    use windows::Win32::UI::WindowsAndMessaging::SetWindowLongW;
    let hwnd = HWND(hwnd as *mut _);
    // SAFETY: modifies WS_EX_TRANSPARENT on a valid window handle owned by this process.
    unsafe {
        let ex = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
        let next = if interactive { ex & !WS_EX_TRANSPARENT.0 } else { ex | WS_EX_TRANSPARENT.0 };
        if next != ex {
            SetWindowLongW(hwnd, GWL_EXSTYLE, next as i32);
        }
    }
}

/// The physical rectangle of a frame around logical `region`, `border` pixels wide as a
/// window on its monitor draws them. It stays on the monitors the region is on: past their edge
/// it would be out of sight or on the next one. (One pixel short of the edge: the taskbar leaves
/// its place for a window that covers a whole monitor.)
fn frame_around(mons: &[Mon], region: Rect, border: f32) -> Rect {
    let p = to_physical(mons, region);
    let b = (border as f64 * monitor_for(mons, p).map(|m| m.monitor.scale).unwrap_or(1.0)).round() as i32;
    let around = Rect::new(p.x - b, p.y - b, p.w + 2 * b, p.h + 2 * b);
    let on = mons.iter().filter(|m| m.physical.intersect(&p).is_some()).fold(Rect::default(), |a, m| a.union(&m.physical));
    if on.is_empty() {
        return around;
    }
    let low = |at: i32, edge: i32| if at < edge { edge + 1 } else { at };
    let high = |at: i32, edge: i32| if at > edge { edge - 1 } else { at };
    let (x, y) = (low(around.x, on.x), low(around.y, on.y));
    Rect::new(x, y, high(around.right(), on.right()) - x, high(around.bottom(), on.bottom()) - y)
}

fn make_passive(hwnd: HWND, hide_from_capture: bool) {
    use windows::Win32::UI::WindowsAndMessaging::{SetLayeredWindowAttributes, SetWindowDisplayAffinity, SetWindowLongW, LWA_ALPHA, WDA_EXCLUDEFROMCAPTURE, WS_EX_NOACTIVATE};
    // SAFETY: style and attribute changes on a valid window handle of this process.
    unsafe {
        let ex = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
        SetWindowLongW(hwnd, GWL_EXSTYLE, (ex | WS_EX_TRANSPARENT.0 | WS_EX_LAYERED.0 | WS_EX_NOACTIVATE.0) as i32);
        // A layered window stays invisible until it has attributes: fully opaque (the
        // content's own alpha does the fading).
        if let Err(e) = SetLayeredWindowAttributes(hwnd, windows::Win32::Foundation::COLORREF(0), 255, LWA_ALPHA) {
            log::warn!("an overlay window may stay invisible: {e}");
        }
        if hide_from_capture && let Err(e) = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE) {
            log::warn!("cannot hide an overlay window from capture: {e}");
        }
    }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Open a local file or folder. A folder always opens: other programs can leave the
/// user's "open folder" association without a command (ShellExecuteW then fails with
/// SE_ERR_NOASSOC), and Explorer shows it all the same.
pub(crate) fn open_path(path: &Path) -> Result<()> {
    match shell_open(&path.to_string_lossy()) {
        Err(e) if path.is_dir() => {
            log::debug!("opening a folder: {e:#}; using Explorer");
            explorer(&format!("\"{}\"", path.display()))
        }
        r => r,
    }
}

/// Start Explorer with `args` exactly as given: it has its own quoting rules.
fn explorer(args: &str) -> Result<()> {
    use std::os::windows::process::CommandExt;
    std::process::Command::new("explorer.exe").raw_arg(args).spawn().context("starting explorer")?;
    Ok(())
}

/// Whether Windows shows animations (Settings > Accessibility > Visual effects).
pub fn animations_enabled() -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{SPI_GETCLIENTAREAANIMATION, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SystemParametersInfoW};
    let mut on = BOOL(1);
    // SAFETY: the call writes one BOOL to `on`, which outlives it.
    let r = unsafe { SystemParametersInfoW(SPI_GETCLIENTAREAANIMATION, 0, Some(&raw mut on as *mut _), SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0)) };
    r.is_err() || on.as_bool()
}

/// Whether the taskbar is light (Settings > Personalization > Colors).
pub fn light_taskbar() -> bool {
    use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
    use windows::core::w;
    let (mut light, mut len) = (0u32, 4u32);
    // SAFETY: reads one DWORD into `light`, whose size `len` gives.
    let r = unsafe {
        RegGetValueW(HKEY_CURRENT_USER, w!(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize"), w!("SystemUsesLightTheme"), RRF_RT_REG_DWORD, None, Some(&raw mut light as *mut _), Some(&mut len))
    };
    r.is_ok() && light == 1
}

/// Why ShellExecuteW failed, in words.
fn shell_error(code: isize) -> String {
    match code {
        2 | 3 => "it doesn't exist".into(),
        5 => "Windows denied access".into(),
        27 | 31 => "Windows has no app set to open it".into(),
        n => format!("Windows error {n}"),
    }
}

/// Open a URI with the default handler (ShellExecuteW "open").
pub(crate) fn shell_open(uri: &str) -> Result<()> {
    let (verb, target) = (wide("open"), wide(uri));
    // SAFETY: NUL-terminated wide strings that outlive the call.
    let r = unsafe { ShellExecuteW(None, PCWSTR(verb.as_ptr()), PCWSTR(target.as_ptr()), PCWSTR::null(), PCWSTR::null(), SW_SHOWNORMAL) };
    if r.0 as isize <= 32 {
        bail!("{}", shell_error(r.0 as isize));
    }
    Ok(())
}

/// Print a file with the app Windows uses for printing its type (ShellExecuteW
/// "print": for images the Windows print dialog). The app reads the file after this
/// returns, so the file must stay for a while.
pub fn print_file(path: &Path) -> Result<()> {
    let (verb, target) = (wide("print"), wide(&path.to_string_lossy()));
    // SAFETY: NUL-terminated wide strings that outlive the call.
    let r = unsafe { ShellExecuteW(None, PCWSTR(verb.as_ptr()), PCWSTR(target.as_ptr()), PCWSTR::null(), PCWSTR::null(), SW_SHOWNORMAL) };
    log::debug!("printing {}: ShellExecuteW gave {}", path.display(), r.0 as isize);
    match r.0 as isize {
        n if n > 32 => Ok(()),
        // SE_ERR_NOASSOC / SE_ERR_ASSOCINCOMPLETE
        31 | 27 => bail!("no app on this PC prints {} files", path.extension().map(|e| e.to_string_lossy().to_uppercase()).unwrap_or_default()),
        n => bail!("printing failed (ShellExecuteW {n})"),
    }
}

/// Whether this process runs as administrator.
pub fn is_elevated() -> bool {
    use windows::Win32::Security::{GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation};
    use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    let (mut token, mut e, mut len) = (Default::default(), TOKEN_ELEVATION::default(), 0u32);
    // SAFETY: queries about this process; the out pointers are valid for their sizes and
    // the token is closed again.
    unsafe {
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).is_err() {
            return false;
        }
        let r = GetTokenInformation(token, TokenElevation, Some(&mut e as *mut _ as *mut _), std::mem::size_of::<TOKEN_ELEVATION>() as u32, &mut len);
        let _ = CloseHandle(token);
        r.is_ok() && e.TokenIsElevated != 0
    }
}

/// Start `exe` as administrator. Windows asks the user first, and this waits for the answer;
/// `Ok(false)`: they said no.
pub fn run_elevated(exe: &Path) -> Result<bool> {
    let (verb, target) = (wide("runas"), wide(&exe.to_string_lossy()));
    // SAFETY: NUL-terminated wide strings that outlive the call.
    let r = unsafe { ShellExecuteW(None, PCWSTR(verb.as_ptr()), PCWSTR(target.as_ptr()), PCWSTR::null(), PCWSTR::null(), SW_SHOWNORMAL) };
    match r.0 as isize {
        n if n > 32 => Ok(true),
        // SE_ERR_ACCESSDENIED: the question was answered with No.
        5 => Ok(false),
        n => bail!("Windows could not start Captare as administrator (ShellExecuteW {n})"),
    }
}

/// Bring a window of any program (a [`WindowInfo`] id) to the front; false when it is gone.
pub fn activate_window(id: &str) -> bool {
    let Some(hwnd) = id.strip_prefix("0x").and_then(|h| isize::from_str_radix(h, 16).ok()) else { return false };
    // SAFETY: only asks whether the handle is a window.
    if !unsafe { windows::Win32::UI::WindowsAndMessaging::IsWindow(Some(HWND(hwnd as *mut _))) }.as_bool() {
        return false;
    }
    force_foreground(hwnd);
    true
}

/// Whether the window identified by `id` (`"0x…"`) is currently the foreground window.
pub fn is_foreground_window(id: &str) -> bool {
    let Some(hwnd) = id.strip_prefix("0x").and_then(|h| isize::from_str_radix(h, 16).ok()) else { return false };
    // SAFETY: plain query.
    unsafe { GetForegroundWindow() }.0 as isize == hwnd
}

/// Physical-pixel cursor position (`GetCursorPos`), without DPI scaling.
pub fn cursor_physical() -> Option<(i32, i32)> {
    let mut p = POINT::default();
    // SAFETY: plain query with valid out pointer.
    unsafe { GetCursorPos(&mut p) }.ok()?;
    Some((p.x, p.y))
}

/// Reveal a file in Explorer with it selected.
pub(crate) fn reveal(path: &Path) -> Result<()> {
    // Only the path in quotes: Explorer doesn't recognise a quoted "/select,…".
    explorer(&format!("/select,\"{}\"", path.display()))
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
        Mon { monitor, physical, unit: scale, work: physical }
    }

    fn desktop<const N: usize>(mut mons: [Mon; N]) -> [Mon; N] {
        share_units(&mut mons);
        mons
    }

    #[test]
    fn the_smallest_part_comes_first() {
        let w = Rect::new(100, 100, 800, 600);
        let parts = snap_parts(vec![w, Rect::new(100, 130, 800, 570), Rect::new(850, 650, 100, 100), Rect::new(120, 140, 40, 20), Rect::new(120, 140, 40, 20), Rect::new(120, 140, 40, 4), Rect::new(0, 0, 50, 50)], w);
        assert_eq!(parts, [Rect::new(120, 140, 40, 20), Rect::new(850, 650, 50, 50), Rect::new(100, 130, 800, 570)]);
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
    fn client_area_of_a_captioned_window() {
        use windows::Win32::UI::WindowsAndMessaging::{CreateWindowExW, DestroyWindow, WINDOW_EX_STYLE, WS_OVERLAPPEDWINDOW};
        // A hidden standard window (title bar and borders): nothing appears on screen.
        // SAFETY: a window of this thread, destroyed below.
        let hwnd = unsafe {
            CreateWindowExW(WINDOW_EX_STYLE(0), windows::core::w!("STATIC"), windows::core::w!("probe"), WS_OVERLAPPEDWINDOW, 100, 100, 400, 300, None, None, None, None)
        }
        .expect("window");
        let mut rc = RECT::default();
        unsafe { GetWindowRect(hwnd, &mut rc) }.unwrap();
        let window = to_rect(&rc);
        let client = client_area(hwnd, window).expect("a captioned window has a separate client area");
        // Below the title bar, inside the window.
        assert!(client.y - window.y >= 20, "{client:?} in {window:?}");
        assert!(window.intersect(&client) == Some(client));
        unsafe { DestroyWindow(hwnd) }.unwrap();
    }

    #[test]
    fn the_recording_frame_goes_around_its_region() {
        let mons = desktop([mon("A", Rect::new(0, 0, 3840, 2160), 1.5)]);
        assert_eq!(frame_around(&mons, Rect::new(200, 100, 1000, 600), 2.0), Rect::new(297, 147, 1506, 906));
        // Differently scaled: the region is in pixels, the frame as thick as its monitor draws it.
        let mons = desktop([mon("A", Rect::new(0, 0, 3840, 2160), 1.5), mon("B", Rect::new(3840, 0, 1920, 1080), 1.0)]);
        assert_eq!(frame_around(&mons, Rect::new(300, 150, 1500, 900), 2.0), Rect::new(297, 147, 1506, 906));
        assert_eq!(frame_around(&mons, Rect::new(4000, 100, 800, 600), 3.0), Rect::new(3997, 97, 806, 606));
        // A whole monitor: inside it, and not on the one beside it. The same for one edge, and for a
        // region over both.
        assert_eq!(frame_around(&mons, Rect::new(3840, 0, 1920, 1080), 3.0), Rect::new(3841, 1, 1918, 1078));
        let side = desktop([mon("A", Rect::new(0, 0, 1920, 1080), 1.0), mon("B", Rect::new(1920, 0, 1920, 1080), 1.0)]);
        assert_eq!(frame_around(&side, Rect::new(0, 0, 1920, 1080), 3.0), Rect::new(1, 1, 1918, 1078));
        assert_eq!(frame_around(&side, Rect::new(1000, 200, 920, 500), 3.0), Rect::new(997, 197, 922, 506));
        assert_eq!(frame_around(&side, Rect::new(1000, 0, 1500, 500), 3.0), Rect::new(997, 1, 1506, 502));
        // A pop-up whose drawing area starts 4 px above and is as large as the window, and
        // one with a frame all around.
        let target = Rect::new(297, 147, 1506, 906);
        assert_eq!(window_for(Rect::new(10, 10, 100, 50), Rect::new(10, 6, 100, 50), target), Rect::new(297, 151, 1506, 906));
        assert_eq!(window_for(Rect::new(10, 10, 100, 50), Rect::new(18, 41, 84, 11), target), Rect::new(289, 116, 1522, 945));
    }

    #[test]
    fn a_raised_frame_covers_its_area() {
        use windows::Win32::UI::WindowsAndMessaging::{CreateWindowExW, DestroyWindow, GetClientRect, WINDOW_EX_STYLE, WS_OVERLAPPEDWINDOW};
        // A hidden window: nothing appears on screen.
        // SAFETY: a window of this thread, destroyed below; out-structs live for the calls.
        unsafe {
            let hwnd = CreateWindowExW(WINDOW_EX_STYLE(0), windows::core::w!("STATIC"), windows::core::w!("probe"), WS_OVERLAPPEDWINDOW, 100, 100, 400, 300, None, None, None, None).expect("window");
            let area = Rect::new(250, 180, 500, 320);
            place(hwnd, Some(area), true);
            let (mut origin, mut rc) = (POINT::default(), RECT::default());
            let _ = ClientToScreen(hwnd, &mut origin);
            GetClientRect(hwnd, &mut rc).unwrap();
            DestroyWindow(hwnd).unwrap();
            assert_eq!(Rect::new(origin.x, origin.y, rc.right, rc.bottom), area);
        }
    }

    #[test]
    fn a_moved_frame_stays_behind_the_recording_bar() {
        use windows::Win32::UI::WindowsAndMessaging::{CreateWindowExW, DestroyWindow, GW_HWNDNEXT, GetWindow, WS_EX_TOPMOST, WS_POPUP};
        // Hidden windows: nothing appears on screen.
        // SAFETY: windows of this thread, destroyed below.
        unsafe {
            let window = || CreateWindowExW(WS_EX_TOPMOST, windows::core::w!("STATIC"), windows::core::w!("probe"), WS_POPUP, 100, 100, 400, 60, None, None, None, None).expect("window");
            let in_front = |a: HWND, b: HWND| std::iter::successors(GetWindow(a, GW_HWNDNEXT).ok(), |w| GetWindow(*w, GW_HWNDNEXT).ok()).any(|w| w == b);
            let (bar, frame) = (window(), window());
            // As the recording opens them: the frame comes last, then the bar is put in front.
            let id = |w: HWND| w.0 as isize;
            passive_frame(id(frame), Rect::new(80, 80, 500, 300), 3.0);
            let covered = in_front(frame, bar);
            set_topmost(id(bar), true);
            let before = in_front(bar, frame);
            set_frame_interactive(id(frame), true);
            set_frame_rect(id(frame), Rect::new(60, 60, 600, 400), 3.0);
            let after = in_front(bar, frame);
            DestroyWindow(frame).unwrap();
            DestroyWindow(bar).unwrap();
            assert_eq!((covered, before, after), (true, true, true));
        }
    }

    #[test]
    fn rectangles_follow_gpui_logical_units() {
        // Two monitors at 150 %.
        let mons = desktop([mon("A", Rect::new(0, 0, 3840, 2160), 1.5), mon("B", Rect::new(-1920, 0, 1920, 1080), 1.5)]);
        assert_eq!(mons[0].monitor.logical, Rect::new(0, 0, 2560, 1440));
        assert_eq!(mons[0].monitor.scale_xy(), (1.5, 1.5));
        assert_eq!(mons[0].monitor.units_per_window_px(), 1.0);
        assert_eq!(mons[1].monitor.logical, Rect::new(-1280, 0, 1280, 720));
        // A window on A, and back to the screenshot's pixels.
        assert_eq!(to_logical(&mons, Rect::new(300, 150, 1500, 900)), Rect::new(200, 100, 1000, 600));
        assert_eq!(mons[0].monitor.logical_to_physical(&Rect::new(200, 100, 1000, 600)), Some(Rect::new(300, 150, 1500, 900)));
        assert_eq!(to_physical(&mons, Rect::new(200, 100, 1000, 600)), Rect::new(300, 150, 1500, 900));
    }

    #[test]
    fn the_cursor_is_drawn_where_it_points() {
        // A text cursor (its middle points) on a monitor to the left.
        assert_eq!(cursor_corner((-900, 500), (16, 16), Rect::new(-1920, 0, 1920, 1080)), (1004, 484));
        use windows::Win32::UI::WindowsAndMessaging::{IDC_IBEAM, LoadCursorW};
        // SAFETY: a shared system cursor, never destroyed.
        let beam = unsafe { LoadCursorW(None, IDC_IBEAM) }.unwrap();
        assert!(hotspot(beam).0 > 0 && hotspot(beam).1 > 0);
    }

    #[test]
    fn a_maximized_window_is_not_full_screen() {
        let screen = Rect::new(1920, 0, 1920, 1080);
        // A game without a frame, and a maximized window with its invisible borders.
        assert!(is_fullscreen(screen, screen, 0x9600_0000));
        assert!(!is_fullscreen(Rect::new(1912, -8, 1936, 1096), screen, 0x15CF_0000));
        // Maximized without a title bar (F11 in some programs).
        assert!(is_fullscreen(screen, screen, 0x1700_0000));
        assert!(!is_fullscreen(Rect::new(1920, 0, 1920, 1040), screen, 0x9600_0000));
    }

    #[test]
    fn turned_monitors_are_not_duplicated() {
        use windows::Win32::Graphics::Dxgi::Common::DXGI_MODE_ROTATION_ROTATE90;
        let r = Rect::new(0, 0, 1080, 1920);
        assert_eq!(duplicable(r, true, DXGI_MODE_ROTATION_IDENTITY), r);
        assert!(duplicable(r, true, DXGI_MODE_ROTATION_ROTATE90).is_empty());
        assert!(duplicable(r, false, DXGI_MODE_ROTATION_IDENTITY).is_empty());
    }

    #[test]
    fn a_region_up_to_the_edge_stays_on_its_monitor() {
        let mons = desktop([mon("A", Rect::new(0, 0, 2560, 1440), 1.25), mon("B", Rect::new(2560, 0, 2560, 1440), 1.25)]);
        assert_eq!(to_physical(&mons, Rect::new(106, 0, 1942, 1152)), Rect::new(133, 0, 2427, 1440));
        // 1366 pixels at 175 % are 780.6 units, taken as 781: the last unit isn't whole.
        let mons = desktop([mon("A", Rect::new(0, 0, 1366, 768), 1.75)]);
        assert_eq!(to_physical(&mons, Rect::new(1, 0, 780, 439)), Rect::new(2, 0, 1364, 768));
    }

    #[test]
    fn the_pointer_is_on_the_monitor_it_is_on() {
        for scale in [1.0, 1.25, 1.5, 1.75, 2.0, 2.25, 3.0] {
            let mons = desktop([mon("A", Rect::new(0, 0, 3840, 2160), scale), mon("B", Rect::new(3840, 0, 3840, 2160), scale), mon("C", Rect::new(-1366, 0, 1366, 768), scale)]);
            for m in &mons {
                let (p, l) = (m.physical, m.monitor.logical);
                for (x, y) in [(p.x, p.y), (p.right() - 1, p.bottom() - 1), (p.x + p.w / 2, p.bottom() - 1)] {
                    let (lx, ly) = point_to_logical(&mons, x, y);
                    assert!(l.contains(lx, ly), "{x},{y} at {scale} gave {lx},{ly}, not in {l:?}");
                }
            }
        }
        let mons = desktop([mon("A", Rect::new(0, 0, 3840, 2160), 2.0)]);
        assert_eq!(point_to_logical(&mons, 3839, 2159), (1919, 1079));
    }

    #[test]
    fn differently_scaled_monitors_share_one_space() {
        // 4K at 150 % with a 1080p monitor at 100 % to its right and one at 125 % to its left.
        let mons = desktop([mon("A", Rect::new(0, 0, 3840, 2160), 1.5), mon("B", Rect::new(3840, 0, 1920, 1080), 1.0), mon("C", Rect::new(-1920, 300, 1920, 1080), 1.25)]);
        for (i, a) in mons.iter().enumerate() {
            assert_eq!(a.monitor.logical, a.physical);
            assert_eq!(a.monitor.scale_xy(), (1.0, 1.0));
            assert_eq!(a.monitor.units_per_window_px(), a.monitor.scale);
            // No two overlap.
            assert!(mons[i + 1..].iter().all(|b| a.monitor.logical.intersect(&b.monitor.logical).is_none()));
        }
        // An area across two monitors is the same area on the screen, in every direction.
        for r in [Rect::new(3700, 100, 400, 300), Rect::new(-200, 400, 500, 300), Rect::new(-100, 350, 4100, 600)] {
            assert_eq!(to_logical(&mons, r), r);
            assert_eq!(to_physical(&mons, r), r);
        }
        // The shots' pixels meet at the edge: left half from A, right half from B.
        let shots: Vec<MonitorShot> = mons
            .iter()
            .zip([10u8, 20, 30])
            .map(|(m, v)| MonitorShot { image: RgbaImage::from_fn(m.physical.w as u32, m.physical.h as u32, |x, y| image::Rgba([v, x as u8, y as u8, 255])), monitor: m.monitor.clone() })
            .collect();
        let img = crate::stitch(&shots, Rect::new(3830, 50, 20, 10));
        assert_eq!(img.dimensions(), (20, 10));
        assert_eq!(img.get_pixel(9, 0).0, [10, 3839u32 as u8, 50, 255]);
        assert_eq!(img.get_pixel(10, 0).0, [20, 0, 50, 255]);
        // The whole desktop, at its own pixels.
        assert_eq!(crate::stitch_all(&shots).dimensions(), (7680, 2160));
    }
}
