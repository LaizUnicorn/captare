//! Linux backends (Wayland and X11).
//!
//! Screenshots: KWin `ScreenShot2`, wlr-screencopy / ext-image-copy-capture (shared-memory
//! frames from the compositor), GNOME Shell / the Screenshot portal, X11 `GetImage`.
//! Window lists come from wherever the desktop offers them (see
//! [`crate::desktop::window_source`]) and are independent of the screenshot backend.

pub(crate) mod compositor_ipc;
pub(crate) mod kwin;
pub(crate) mod portal_shot;
pub(crate) mod toplevel;
pub(crate) mod wayland;
pub(crate) mod wlr;
pub(crate) mod x11;

use anyhow::{Result, anyhow, bail};
use captare_core::Layout;
use captare_core::config::CaptureBackend;

use crate::{Backend, Desktop, MonitorShot, SessionKind, WindowInfo, WindowShot, WindowSource, desktop, session_kind};

/// Monitor layout for the current session type.
pub(crate) fn session_layout() -> Result<Layout> {
    match session_kind() {
        SessionKind::Wayland => wayland::layout(),
        _ => x11::layout(),
    }
}

fn boxed<B: Backend + 'static>(b: B) -> Box<dyn Backend> {
    Box::new(b)
}

fn create_one(choice: CaptureBackend) -> Result<Box<dyn Backend>> {
    Ok(match choice {
        CaptureBackend::Kwin => boxed(kwin::KwinBackend::new()?),
        CaptureBackend::WlrScreencopy => boxed(wlr::ShmBackend::new(wlr::Protocol::WlrScreencopy)?),
        CaptureBackend::ExtImageCopy => boxed(wlr::ShmBackend::new(wlr::Protocol::ExtImageCopy)?),
        CaptureBackend::Gnome => boxed(portal_shot::PortalBackend::gnome()),
        CaptureBackend::Portal => boxed(portal_shot::PortalBackend::new()?),
        CaptureBackend::X11 => boxed(x11::X11Backend::new()?),
        CaptureBackend::Auto => bail!("auto is not a backend"),
    })
}

pub(crate) fn create_backend(choice: CaptureBackend) -> Result<Box<dyn Backend>> {
    if choice != CaptureBackend::Auto {
        log::debug!("capture backend {choice:?} is set in the settings");
        return create_one(choice);
    }
    let session = session_kind();
    let chain = crate::desktop::screenshot_chain(session, desktop(), crate::wayland_globals());
    log::debug!("capture backends to try on {} ({session:?}): {chain:?}", desktop().name());
    let mut errors = Vec::new();
    for b in &chain {
        match create_one(*b) {
            Ok(backend) => {
                if !errors.is_empty() {
                    log::info!("capture backend {b:?} chosen after: {}", errors.join("; "));
                }
                return Ok(backend);
            }
            Err(e) => {
                log::warn!("capture backend {b:?} unavailable: {e:#}");
                errors.push(format!("{b:?}: {e:#}"));
            }
        }
    }
    if chain.is_empty() {
        bail!("no screen capture mechanism for this session");
    }
    Err(anyhow!("no screen capture backend works on {} ({session:?}): {}", desktop().name(), errors.join("; ")))
}

/// Every window the desktop reports, topmost first (rectangles may be empty).
pub(crate) fn windows() -> Result<Vec<WindowInfo>> {
    match crate::window_source() {
        WindowSource::KwinScript => Ok(kwin::script_report()?.windows),
        WindowSource::Hyprland => compositor_ipc::hyprland_windows(),
        WindowSource::Sway => compositor_ipc::sway_windows(),
        WindowSource::Niri => compositor_ipc::niri_windows(),
        WindowSource::Wayfire => compositor_ipc::wayfire_windows(),
        WindowSource::WlrForeignToplevel | WindowSource::ExtToplevelList | WindowSource::CosmicToplevel => toplevel::list(),
        WindowSource::Ewmh => x11::X11Backend::new()?.windows_list(),
        WindowSource::None => Ok(Vec::new()),
    }
}

/// The focused window, if the desktop says which it is.
pub(crate) fn active_window() -> Result<Option<WindowInfo>> {
    match crate::window_source() {
        WindowSource::Niri => compositor_ipc::niri_focused_window(),
        WindowSource::None => Ok(None),
        _ => Ok(windows()?.into_iter().find(|w| w.active && !w.part)),
    }
}

/// Pointer position in logical coordinates, where the desktop tells it.
pub(crate) fn cursor() -> Option<(i32, i32)> {
    match crate::window_source() {
        WindowSource::KwinScript => kwin::script_report().ok()?.cursor,
        WindowSource::Hyprland => compositor_ipc::hyprland_cursor(),
        WindowSource::Ewmh => x11::X11Backend::new().ok()?.pointer(),
        _ => None,
    }
}

/// Active-window capture for backends that can only grab whole outputs: find the active
/// window's rectangle and crop it out of a screen grab. On desktops that don't tell where
/// windows are, the portal's interactive picker is used (GNOME) or a clear error is given.
pub(crate) fn capture_active_by_crop(backend: &dyn Backend, show_cursor: bool) -> Result<WindowShot> {
    let source = crate::window_source();
    if source == WindowSource::None {
        log::info!("{} does not expose the active window; asking the portal to pick one", desktop().name());
        return interactive_portal_window();
    }
    let active = backend.active_window()?;
    let Some(active) = active else {
        bail!("{} did not report an active window", desktop().name());
    };
    if active.logical.is_empty() {
        // Wayfire tells positions over its IPC socket, which needs two plugins.
        let fix = if desktop() == Desktop::Wayfire { " (or add `ipc ipc-rules` to `plugins` in wayfire.ini, then restart Wayfire)" } else { "" };
        bail!(
            "{} does not tell where the active window ({}) is, so it cannot be cropped out of the screen; use Pick Window or a region capture instead{fix}",
            desktop().name(),
            if active.app_id.is_empty() { active.title.as_str() } else { active.app_id.as_str() }
        );
    }
    log::debug!("cutting the active window ({}) out of the screen", crate::util::rect_text(&active.logical));
    let shots = backend.capture_monitors(show_cursor)?;
    Ok(crop_window(&shots, active))
}

/// Cut `window` out of `shots` (it may span monitors).
pub(crate) fn crop_window(shots: &[MonitorShot], window: WindowInfo) -> WindowShot {
    let layout = Layout { monitors: shots.iter().map(|s| s.monitor.clone()).collect() };
    let rect = layout.clamp(&window.logical);
    let scale = layout.max_scale_in(&rect);
    let image = crate::stitch(shots, rect);
    WindowShot { info: Some(window), image, scale }
}

/// Let the user pick a window through the Screenshot portal's interactive mode.
pub(crate) fn interactive_portal_window() -> Result<WindowShot> {
    portal_shot::require_screenshot_portal()?;
    let image = portal_shot::portal_screenshot(true)?;
    let scale = session_layout().ok().map(|l| l.monitors.iter().map(|m| m.scale).fold(1.0, f64::max)).unwrap_or(1.0);
    Ok(WindowShot { info: None, image, scale })
}

#[cfg(test)]
mod tests {
    use super::*;
    use captare_core::{Monitor, Rect};
    use image::RgbaImage;

    #[test]
    fn crop_spans_mixed_dpi_monitors() {
        let mon = |name: &str, x, w, scale: f64| Monitor {
            name: name.into(),
            description: String::new(),
            logical: Rect::new(x, 0, w, 1000),
            physical_width: (w as f64 * scale) as u32,
            physical_height: (1000.0 * scale) as u32,
            scale,
            refresh_mhz: 0,
            primary: x == 0,
        };
        let shots = vec![
            MonitorShot { monitor: mon("A", 0, 1000, 1.0), image: RgbaImage::new(1000, 1000) },
            MonitorShot { monitor: mon("B", 1000, 800, 1.5), image: RgbaImage::new(1200, 1500) },
        ];
        let w = WindowInfo { id: "1".into(), title: "t".into(), app_id: "a".into(), logical: Rect::new(900, 100, 200, 100), pid: None, active: true, part: false };
        let shot = crop_window(&shots, w);
        assert_eq!(shot.scale, 1.5);
        assert_eq!((shot.image.width(), shot.image.height()), (300, 150));
        // Partly off-screen windows are clamped to the desktop.
        let w = WindowInfo { id: "2".into(), title: String::new(), app_id: String::new(), logical: Rect::new(-50, -50, 100, 100), pid: None, active: true, part: false };
        let shot = crop_window(&shots, w);
        assert_eq!((shot.image.width(), shot.image.height()), (50, 50));
    }
}
