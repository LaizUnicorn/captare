//! Shared-memory screen capture through compositor protocols:
//! `wlr-screencopy-unstable-v1` (Sway, Hyprland, Wayfire, labwc, niri, river, Qtile) and
//! `ext-image-copy-capture-v1` (COSMIC, wlroots 0.19+, newer niri).

use std::sync::Mutex;

use anyhow::{Result, bail};
use captare_core::Layout;

use super::wayland::Wayland;
use crate::{Backend, MonitorShot, WindowInfo, WindowShot};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Protocol {
    WlrScreencopy,
    ExtImageCopy,
}

pub(crate) struct ShmBackend {
    protocol: Protocol,
    wl: Mutex<Wayland>,
}

impl ShmBackend {
    pub fn new(protocol: Protocol) -> Result<ShmBackend> {
        let wl = Wayland::connect()?;
        match protocol {
            Protocol::WlrScreencopy if !wl.has_screencopy() => bail!("the compositor does not offer wlr-screencopy"),
            Protocol::ExtImageCopy if !wl.has_ext_image_copy() => bail!("the compositor does not offer ext-image-copy-capture"),
            _ => {}
        }
        Ok(ShmBackend { protocol, wl: Mutex::new(wl) })
    }
}

impl Backend for ShmBackend {
    fn name(&self) -> &'static str {
        match self.protocol {
            Protocol::WlrScreencopy => "wlr-screencopy",
            Protocol::ExtImageCopy => "ext-image-copy",
        }
    }

    fn layout(&self) -> Result<Layout> {
        // Re-query: outputs may have been hot-plugged since construction.
        super::wayland::layout()
    }

    fn capture_monitors(&self, show_cursor: bool) -> Result<Vec<MonitorShot>> {
        let mut g = self.wl.lock().map_err(|_| anyhow::anyhow!("wayland state poisoned"))?;
        // A fresh connection picks up hot-plugged outputs (and recovers from a compositor
        // restart).
        match Wayland::connect() {
            Ok(fresh) => *g = fresh,
            Err(e) => log::warn!("no new Wayland connection, using the old one: {e:#}"),
        }
        match self.protocol {
            Protocol::WlrScreencopy => g.screencopy_all(show_cursor),
            Protocol::ExtImageCopy => g.ext_copy_all(show_cursor),
        }
    }

    fn capture_monitor(&self, index: usize, show_cursor: bool) -> Result<MonitorShot> {
        let mut g = self.wl.lock().map_err(|_| anyhow::anyhow!("wayland state poisoned"))?;
        match Wayland::connect() {
            Ok(fresh) => *g = fresh,
            Err(e) => log::warn!("no new Wayland connection, using the old one: {e:#}"),
        }
        g.capture_one(index, self.protocol == Protocol::ExtImageCopy, show_cursor)
    }

    fn capture_active_window(&self, show_cursor: bool, _decorations: bool) -> Result<WindowShot> {
        super::capture_active_by_crop(self, show_cursor)
    }

    fn capture_window_interactive(&self, _show_cursor: bool, _decorations: bool) -> Result<WindowShot> {
        // Only reached when the desktop gives no window list for the overlay's own picker.
        super::interactive_portal_window()
    }

    fn windows(&self) -> Result<Vec<WindowInfo>> {
        super::windows()
    }

    fn active_window(&self) -> Result<Option<WindowInfo>> {
        super::active_window()
    }

    fn cursor_position(&self) -> Option<(i32, i32)> {
        super::cursor()
    }
}
