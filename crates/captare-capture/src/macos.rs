//! macOS backend: CoreGraphics display and window images.
//!
//! CoreGraphics global coordinates are points with a top-left origin, which is exactly
//! Captare's logical space; each display's backing scale comes from its display mode.
//! Capturing requires the Screen Recording permission (System Settings → Privacy).

use anyhow::{anyhow, bail, Result};
use captare_core::{Layout, Monitor, Rect};
use core_foundation::array::CFArray;
use core_foundation::base::{CFType, TCFType};
use core_foundation::dictionary::CFDictionary;
use core_foundation::number::CFNumber;
use core_foundation::string::CFString;
use core_graphics::display::{CGDisplay, CGRect};
use core_graphics::event::CGEvent;
use core_graphics::event_source::{CGEventSource, CGEventSourceStateID};
use core_graphics::image::CGImage;
use core_graphics::window as cgw;
use image::RgbaImage;

use crate::{Backend, MonitorShot, WindowInfo, WindowShot};

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGEventSourceButtonState(state: i32, button: u32) -> bool;
    fn CGEventSourceKeyState(state: i32, key: u16) -> bool;
    fn CGPreflightScreenCaptureAccess() -> bool;
    fn CGRequestScreenCaptureAccess() -> bool;
}

pub(crate) struct MacBackend;

impl MacBackend {
    pub fn new() -> Result<MacBackend> {
        // SAFETY: plain CoreGraphics queries without arguments.
        unsafe {
            if !CGPreflightScreenCaptureAccess() {
                let granted = CGRequestScreenCaptureAccess();
                log::warn!("the Screen Recording permission was missing; asked for it: {}", if granted { "granted" } else { "not granted (yet)" });
            }
        }
        Ok(MacBackend)
    }
}

fn cg_to_rgba(img: &CGImage) -> Result<RgbaImage> {
    if img.bits_per_pixel() != 32 {
        bail!("unsupported CGImage pixel size {}", img.bits_per_pixel());
    }
    let data = img.data();
    // Default screen images are BGRA premultiplied-first (little endian 32-bit ARGB).
    crate::util::bgra_to_rgba(data.bytes(), img.width() as u32, img.height() as u32, img.bytes_per_row(), true, true)
        .ok_or_else(|| anyhow!("CGImage buffer truncated"))
}

fn rect_from_cg(r: &CGRect) -> Rect {
    Rect::new(r.origin.x.round() as i32, r.origin.y.round() as i32, r.size.width.round() as i32, r.size.height.round() as i32)
}

fn dict_num(d: &CFDictionary<CFString, CFType>, key: &str) -> Option<f64> {
    d.find(CFString::new(key)).and_then(|v| v.downcast::<CFNumber>()).and_then(|n| n.to_f64())
}

fn dict_str(d: &CFDictionary<CFString, CFType>, key: &str) -> Option<String> {
    d.find(CFString::new(key)).and_then(|v| v.downcast::<CFString>()).map(|s| s.to_string())
}

fn window_list() -> Vec<(u32, WindowInfo)> {
    let opts = cgw::kCGWindowListOptionOnScreenOnly | cgw::kCGWindowListExcludeDesktopElements;
    let Some(arr) = cgw::copy_window_info(opts, cgw::kCGNullWindowID) else {
        log::warn!("macOS gave no window list");
        return Vec::new();
    };
    // SAFETY: CGWindowListCopyWindowInfo returns a CFArray of CFDictionary.
    let arr: CFArray<CFDictionary<CFString, CFType>> = unsafe { CFArray::wrap_under_get_rule(arr.as_concrete_TypeRef()) };
    let mut out = Vec::new();
    let mut first = true;
    for d in arr.iter() {
        if dict_num(&d, "kCGWindowLayer").unwrap_or(1.0) != 0.0 {
            continue;
        }
        let Some(id) = dict_num(&d, "kCGWindowNumber").map(|n| n as u32) else { continue };
        let Some(bounds) = d.find(CFString::new("kCGWindowBounds")).and_then(|v| v.downcast::<CFDictionary>()) else {
            continue;
        };
        // SAFETY: kCGWindowBounds is a CFDictionary<CFString, CFNumber>.
        let b: CFDictionary<CFString, CFType> = unsafe { CFDictionary::wrap_under_get_rule(bounds.as_concrete_TypeRef()) };
        let r = Rect::new(
            dict_num(&b, "X").unwrap_or(0.0) as i32,
            dict_num(&b, "Y").unwrap_or(0.0) as i32,
            dict_num(&b, "Width").unwrap_or(0.0) as i32,
            dict_num(&b, "Height").unwrap_or(0.0) as i32,
        );
        if r.is_empty() {
            continue;
        }
        out.push((
            id,
            WindowInfo {
                id: id.to_string(),
                title: dict_str(&d, "kCGWindowName").unwrap_or_default(),
                app_id: dict_str(&d, "kCGWindowOwnerName").unwrap_or_default(),
                logical: r,
                pid: dict_num(&d, "kCGWindowOwnerPID").map(|p| p as u32),
                active: first,
                part: false,
            },
        ));
        first = false;
    }
    out
}

fn capture_window(id: u32, info: WindowInfo) -> Result<WindowShot> {
    let img = cgw::create_image(
        CGRect::new(&core_graphics::geometry::CGPoint::new(0.0, 0.0), &core_graphics::geometry::CGSize::new(0.0, 0.0)),
        cgw::kCGWindowListOptionIncludingWindow,
        id,
        cgw::kCGWindowImageBoundsIgnoreFraming | cgw::kCGWindowImageBestResolution,
    )
    .ok_or_else(|| anyhow!("could not capture window (Screen Recording permission?)"))?;
    let image = cg_to_rgba(&img)?;
    let scale = if info.logical.w > 0 { image.width() as f64 / info.logical.w as f64 } else { 1.0 };
    Ok(WindowShot { info: Some(info), image, scale })
}

pub fn cursor() -> Option<(i32, i32)> {
    let src = CGEventSource::new(CGEventSourceStateID::CombinedSessionState).ok()?;
    let p = CGEvent::new(src).ok()?.location();
    // Not rounded: at a display's far edge that would be on the next one.
    Some((p.x.floor() as i32, p.y.floor() as i32))
}

impl Backend for MacBackend {
    fn name(&self) -> &'static str {
        "coregraphics"
    }

    fn layout(&self) -> Result<Layout> {
        let ids = CGDisplay::active_displays().map_err(|e| anyhow!("CGGetActiveDisplayList failed: {e}"))?;
        let monitors = ids
            .into_iter()
            .map(|id| {
                let d = CGDisplay::new(id);
                let logical = rect_from_cg(&d.bounds());
                let (pw, ph) = d
                    .display_mode()
                    .map(|m| (m.pixel_width() as u32, m.pixel_height() as u32))
                    .unwrap_or((d.pixels_wide() as u32, d.pixels_high() as u32));
                let scale = if logical.w > 0 { pw as f64 / logical.w as f64 } else { 1.0 };
                Monitor {
                    name: format!("display-{id}"),
                    description: format!("Display {id}"),
                    logical,
                    physical_width: pw,
                    physical_height: ph,
                    scale,
                    refresh_mhz: d.display_mode().map(|m| (m.refresh_rate() * 1000.0) as u32).unwrap_or(0),
                    primary: d.is_main(),
                }
            })
            .collect();
        Ok(Layout { monitors })
    }

    fn capture_monitors(&self, _show_cursor: bool) -> Result<Vec<MonitorShot>> {
        let layout = self.layout()?;
        let ids = CGDisplay::active_displays().map_err(|e| anyhow!("CGGetActiveDisplayList failed: {e}"))?;
        ids.into_iter()
            .zip(layout.monitors)
            .map(|(id, monitor)| {
                let img = CGDisplay::new(id).image().ok_or_else(|| anyhow!("CGDisplayCreateImage failed (Screen Recording permission?)"))?;
                Ok(MonitorShot { image: cg_to_rgba(&img)?, monitor })
            })
            .collect()
    }

    fn capture_active_window(&self, _show_cursor: bool, _decorations: bool) -> Result<WindowShot> {
        let (id, info) = window_list().into_iter().next().ok_or_else(|| anyhow!("no window"))?;
        capture_window(id, info)
    }

    fn capture_window_interactive(&self, _show_cursor: bool, _decorations: bool) -> Result<WindowShot> {
        // Wait for a left click (Escape cancels), then capture the window under it. A
        // button still held from the click that started this is let go of first, as on
        // Windows: it would pick the window under it at once.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        // SAFETY: a plain state query (state 0 = combined session, button 0 = left).
        while unsafe { CGEventSourceButtonState(0, 0) } && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        loop {
            // SAFETY: plain state queries (state 0 = combined session, button 0 = left, key 53 = Escape).
            let (down, esc) = unsafe { (CGEventSourceButtonState(0, 0), CGEventSourceKeyState(0, 53)) };
            if esc {
                bail!("capture cancelled");
            }
            if down {
                break;
            }
            if std::time::Instant::now() > deadline {
                bail!("window selection timed out");
            }
            std::thread::sleep(std::time::Duration::from_millis(15));
        }
        let (x, y) = cursor().ok_or_else(|| anyhow!("no cursor position"))?;
        let (id, info) = window_list()
            .into_iter()
            .find(|(_, w)| w.logical.contains(x, y))
            .ok_or_else(|| anyhow!("no window under the pointer"))?;
        capture_window(id, info)
    }

    fn windows(&self) -> Result<Vec<WindowInfo>> {
        Ok(window_list().into_iter().map(|(_, w)| w).collect())
    }

    fn cursor_position(&self) -> Option<(i32, i32)> {
        cursor()
    }
}
