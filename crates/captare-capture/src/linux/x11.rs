//! Native X11 backend: RandR monitors, core `GetImage` capture, XFixes cursor, EWMH
//! window list and an interactive window picker. Works with every EWMH window manager
//! (xfwm4, Muffin, Marco, Openbox, KWin/Mutter on X11, i3, bspwm, Qtile, …).
//!
//! X11 coordinates are physical pixels. Captare's logical space on X11 is physical
//! divided by one global scale, computed exactly like gpui does for its windows
//! (`GPUI_X11_SCALE_FACTOR`, else `Xft.dpi / 96`, else the primary monitor's RandR DPI),
//! so overlay windows, selections and window rectangles agree.

use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use captare_core::{Layout, Monitor, Rect};
use image::RgbaImage;
use x11rb::connection::{Connection as _, RequestConnection as _};
use x11rb::protocol::randr::ConnectionExt as _;
use x11rb::protocol::xfixes::ConnectionExt as _;
use x11rb::protocol::xproto::{self, ConnectionExt as _, ImageFormat, Window};
use x11rb::rust_connection::RustConnection;

use crate::{Backend, MonitorShot, WindowInfo, WindowShot};

/// How long the interactive window picker waits for a click.
const PICK_TIMEOUT: Duration = Duration::from_secs(60);

x11rb::atom_manager! {
    pub(crate) Atoms: AtomsCookie {
        _NET_CLIENT_LIST_STACKING,
        _NET_CLIENT_LIST,
        _NET_ACTIVE_WINDOW,
        _NET_WM_NAME,
        _NET_WM_PID,
        _NET_FRAME_EXTENTS,
        _NET_WM_STATE,
        _NET_WM_STATE_HIDDEN,
        _NET_WM_DESKTOP,
        _NET_CURRENT_DESKTOP,
        _NET_WM_WINDOW_TYPE,
        _NET_WM_WINDOW_TYPE_DESKTOP,
        _GTK_FRAME_EXTENTS,
        UTF8_STRING,
        WM_CLASS,
        WM_NAME,
        WM_STATE,
    }
}

pub(crate) struct X11Backend {
    conn: RustConnection,
    screen: usize,
    root: Window,
    atoms: Atoms,
    scale: f64,
}

impl X11Backend {
    pub fn new() -> Result<X11Backend> {
        let (conn, screen) = x11rb::connect(None).context("connecting to the X server (is DISPLAY set?)")?;
        let root = conn.setup().roots[screen].root;
        let atoms = Atoms::new(&conn)?.reply()?;
        let (scale, from) = scale_factor(&conn, root);
        note_scale(scale, from);
        Ok(X11Backend { conn, screen, root, atoms, scale })
    }

    fn to_logical(&self, r: Rect) -> Rect {
        scale_rect(r, 1.0 / self.scale)
    }

    /// The whole screen now: the size in the connection's setup data stays as it was when
    /// Captare connected, also after a monitor was added.
    pub(crate) fn screen_rect(&self) -> Rect {
        if let Some(g) = self.conn.get_geometry(self.root).ok().and_then(|c| c.reply().ok()) {
            return Rect::new(0, 0, g.width as i32, g.height as i32);
        }
        let s = &self.conn.setup().roots[self.screen];
        Rect::new(0, 0, s.width_in_pixels as i32, s.height_in_pixels as i32)
    }

    /// Monitors with their physical rectangles.
    fn monitors(&self) -> Vec<(Monitor, Rect)> {
        let mut out = Vec::new();
        let reply = self.conn.randr_get_monitors(self.root, true).ok().and_then(|c| c.reply().ok());
        for m in reply.map(|r| r.monitors).unwrap_or_default() {
            let name = self
                .conn
                .get_atom_name(m.name)
                .ok()
                .and_then(|c| c.reply().ok())
                .map(|r| String::from_utf8_lossy(&r.name).into_owned())
                .unwrap_or_default();
            let phys = Rect::new(m.x as i32, m.y as i32, m.width as i32, m.height as i32);
            if phys.is_empty() {
                continue;
            }
            let mut mon = self.monitor(name, phys, m.primary);
            mon.refresh_mhz = m.outputs.first().and_then(|o| self.output_refresh_mhz(*o)).unwrap_or(0);
            out.push((mon, phys));
        }
        // Xinerama-only multi-head (Xephyr/Xvfb `+xinerama`, some VNC and NVIDIA setups):
        // RandR reports one output while Xinerama knows every screen.
        let xin = self.xinerama_screens();
        if xin.len() > out.len() {
            log::debug!("RandR knows {} monitor(s), Xinerama {}: using Xinerama's", out.len(), xin.len());
            out = xin.into_iter().enumerate().map(|(i, phys)| (self.monitor(format!("screen-{i}"), phys, i == 0), phys)).collect();
        }
        if out.is_empty() {
            // No RandR 1.5 (Xvfb, Xephyr, old servers): one monitor = the whole screen.
            let phys = self.screen_rect();
            log::debug!("the X server lists no monitors: the whole screen ({}) is one", crate::util::rect_text(&phys));
            out.push((self.monitor("screen".into(), phys, true), phys));
        }
        if !out.iter().any(|(m, _)| m.primary) {
            out[0].0.primary = true;
        }
        out
    }

    /// The refresh rate of an output's current mode in mHz (dot clock / total pixels).
    fn output_refresh_mhz(&self, output: x11rb::protocol::randr::Output) -> Option<u32> {
        use x11rb::protocol::randr::{ConnectionExt as _, ModeFlag};
        let res = self.conn.randr_get_screen_resources_current(self.root).ok()?.reply().ok()?;
        let crtc = self.conn.randr_get_output_info(output, res.config_timestamp).ok()?.reply().ok()?.crtc;
        let mode = self.conn.randr_get_crtc_info(crtc, res.config_timestamp).ok()?.reply().ok()?.mode;
        let m = res.modes.iter().find(|m| m.id == mode)?;
        let mut pixels = m.htotal as u64 * m.vtotal as u64;
        let flags = u32::from(m.mode_flags);
        if flags & u32::from(ModeFlag::DOUBLE_SCAN) != 0 {
            pixels *= 2;
        }
        if flags & u32::from(ModeFlag::INTERLACE) != 0 {
            pixels /= 2;
        }
        (pixels > 0).then(|| (m.dot_clock as u64 * 1000 / pixels) as u32).filter(|r| *r > 0)
    }

    /// Physical rectangles of the Xinerama screens (empty when Xinerama is inactive).
    fn xinerama_screens(&self) -> Vec<Rect> {
        use x11rb::protocol::xinerama::ConnectionExt as _;
        if self.conn.extension_information(x11rb::protocol::xinerama::X11_EXTENSION_NAME).ok().flatten().is_none() {
            return Vec::new();
        }
        if !self.conn.xinerama_is_active().ok().and_then(|c| c.reply().ok()).is_some_and(|r| r.state != 0) {
            return Vec::new();
        }
        let screens = self.conn.xinerama_query_screens().ok().and_then(|c| c.reply().ok()).map(|r| r.screen_info).unwrap_or_default();
        screens.iter().map(|s| Rect::new(s.x_org as i32, s.y_org as i32, s.width as i32, s.height as i32)).filter(|r| !r.is_empty()).collect()
    }

    fn monitor(&self, name: String, phys: Rect, primary: bool) -> Monitor {
        Monitor {
            description: name.clone(),
            name,
            logical: self.to_logical(phys),
            physical_width: phys.w as u32,
            physical_height: phys.h as u32,
            scale: self.scale,
            refresh_mhz: 0,
            primary,
        }
    }

    fn layout_impl(&self) -> Layout {
        Layout { monitors: self.monitors().into_iter().map(|(m, _)| m).collect() }
    }

    /// Grab a physical rectangle of the root window.
    fn grab(&self, r: Rect, cursor: bool) -> Result<RgbaImage> {
        let r = r.intersect(&self.screen_rect()).ok_or_else(|| anyhow!("capture rectangle is off-screen"))?;
        if r.w > 32768 || r.h > 32768 {
            bail!("invalid capture rectangle");
        }
        let (w, h) = (r.w as u32, r.h as u32);
        let mut out = RgbaImage::new(w, h);
        // Fetch in strips that fit the server's maximum request length (and ~16 MiB).
        let max_bytes = (self.conn.maximum_request_bytes().saturating_sub(64)).min(16 << 20);
        let strip = (max_bytes / (w as usize * 4)).clamp(1, h as usize) as u32;
        let mut y = 0u32;
        while y < h {
            let sh = strip.min(h - y);
            let reply = self
                .conn
                .get_image(ImageFormat::Z_PIXMAP, self.root, r.x as i16, (r.y + y as i32) as i16, w as u16, sh as u16, !0)?
                .reply()
                .context("X11 GetImage failed (a rootless Xwayland server cannot be captured this way: in a Wayland session use a Wayland backend)")?;
            if reply.depth != 24 && reply.depth != 32 {
                bail!("unsupported X visual depth {} (only 24/32-bit TrueColor screens are supported)", reply.depth);
            }
            let stride = w as usize * 4;
            let part = crate::util::bgra_to_rgba(&reply.data, w, sh, stride, false, false).ok_or_else(|| anyhow!("short GetImage reply"))?;
            image::imageops::replace(&mut out, &part, 0, y as i64);
            y += sh;
        }
        if cursor && let Err(e) = self.overlay_cursor(&mut out, r) {
            log::warn!("the cursor is missing in the capture: {e:#}");
        }
        Ok(out)
    }

    fn overlay_cursor(&self, img: &mut RgbaImage, r: Rect) -> Result<()> {
        self.conn.xfixes_query_version(5, 0)?.reply()?;
        let c = self.conn.xfixes_get_cursor_image()?.reply()?;
        let ox = c.x as i32 - c.xhot as i32 - r.x;
        let oy = c.y as i32 - c.yhot as i32 - r.y;
        for cy in 0..c.height as i32 {
            for cx in 0..c.width as i32 {
                let (px, py) = (ox + cx, oy + cy);
                if px < 0 || py < 0 || px >= img.width() as i32 || py >= img.height() as i32 {
                    continue;
                }
                let Some(&argb) = c.cursor_image.get((cy * c.width as i32 + cx) as usize) else { continue };
                let a = (argb >> 24) & 0xff;
                if a == 0 {
                    continue;
                }
                // Premultiplied ARGB "over" straight RGBA.
                let dst = img.get_pixel_mut(px as u32, py as u32);
                let inv = 255 - a;
                let sr = (argb >> 16) & 0xff;
                let sg = (argb >> 8) & 0xff;
                let sb = argb & 0xff;
                dst.0[0] = (sr + dst.0[0] as u32 * inv / 255).min(255) as u8;
                dst.0[1] = (sg + dst.0[1] as u32 * inv / 255).min(255) as u8;
                dst.0[2] = (sb + dst.0[2] as u32 * inv / 255).min(255) as u8;
                dst.0[3] = (a + dst.0[3] as u32 * inv / 255).min(255) as u8;
            }
        }
        Ok(())
    }

    fn prop_u32s(&self, win: Window, atom: u32, ty: impl Into<u32>) -> Vec<u32> {
        self.conn
            .get_property(false, win, atom, ty.into(), 0, 4096)
            .ok()
            .and_then(|c| c.reply().ok())
            .and_then(|r| r.value32().map(|v| v.collect()))
            .unwrap_or_default()
    }

    fn prop_bytes(&self, win: Window, atom: u32, ty: impl Into<u32>) -> Vec<u8> {
        self.conn.get_property(false, win, atom, ty.into(), 0, 16384).ok().and_then(|c| c.reply().ok()).map(|r| r.value).unwrap_or_default()
    }

    /// (info, physical frame rect) of a managed client window.
    fn window_info(&self, win: Window, active: Window, decorations: bool) -> Option<(WindowInfo, Rect)> {
        let attrs = self.conn.get_window_attributes(win).ok()?.reply().ok()?;
        if attrs.map_state != xproto::MapState::VIEWABLE {
            return None;
        }
        let state = self.prop_u32s(win, self.atoms._NET_WM_STATE, xproto::AtomEnum::ATOM);
        if state.contains(&self.atoms._NET_WM_STATE_HIDDEN) {
            return None;
        }
        let types = self.prop_u32s(win, self.atoms._NET_WM_WINDOW_TYPE, xproto::AtomEnum::ATOM);
        if types.contains(&self.atoms._NET_WM_WINDOW_TYPE_DESKTOP) {
            return None;
        }
        let geo = self.conn.get_geometry(win).ok()?.reply().ok()?;
        let pos = self.conn.translate_coordinates(win, self.root, 0, 0).ok()?.reply().ok()?;
        let client = Rect::new(pos.dst_x as i32, pos.dst_y as i32, geo.width as i32, geo.height as i32);
        let mut frame = self.prop_u32s(win, self.atoms._NET_FRAME_EXTENTS, xproto::AtomEnum::CARDINAL);
        if frame.is_empty() && geo.border_width > 0 {
            // Window managers that draw the border as the X window border (bspwm) and
            // don't publish _NET_FRAME_EXTENTS.
            frame = vec![geo.border_width as u32; 4];
        }
        let gtk = self.prop_u32s(win, self.atoms._GTK_FRAME_EXTENTS, xproto::AtomEnum::CARDINAL);
        let phys = frame_rect(client, decorations.then_some(frame.as_slice()), &gtk);
        let mut title = String::from_utf8_lossy(&self.prop_bytes(win, self.atoms._NET_WM_NAME, self.atoms.UTF8_STRING)).into_owned();
        if title.is_empty() {
            title = String::from_utf8_lossy(&self.prop_bytes(win, self.atoms.WM_NAME, xproto::AtomEnum::ANY)).into_owned();
        }
        let app_id = wm_class_name(&self.prop_bytes(win, self.atoms.WM_CLASS, xproto::AtomEnum::STRING)).unwrap_or_default();
        let pid = self.prop_u32s(win, self.atoms._NET_WM_PID, xproto::AtomEnum::CARDINAL).first().copied();
        Some((WindowInfo { id: win.to_string(), title, app_id, logical: self.to_logical(phys), pid, active: win == active, part: false }, phys))
    }

    /// Client windows, topmost first. Uses `_NET_CLIENT_LIST_STACKING`, else
    /// `_NET_CLIENT_LIST` ordered by the server's stacking, else top-level windows that
    /// carry `WM_STATE` (window managers without EWMH lists).
    fn client_windows(&self) -> Vec<Window> {
        let mut list = self.prop_u32s(self.root, self.atoms._NET_CLIENT_LIST_STACKING, xproto::AtomEnum::WINDOW);
        if !list.is_empty() {
            list.reverse(); // the stacking list is bottom-to-top
            return list;
        }
        let tree_order = self.stacking_clients();
        let clients = self.prop_u32s(self.root, self.atoms._NET_CLIENT_LIST, xproto::AtomEnum::WINDOW);
        if clients.is_empty() {
            log::debug!("the window manager lists no windows: {} found by WM_STATE", tree_order.len());
            return tree_order;
        }
        order_by(&clients, &tree_order)
    }

    /// Client windows (with `WM_STATE`) in server stacking order, topmost first: the
    /// root's children may be WM frames, so look one level down for the client.
    fn stacking_clients(&self) -> Vec<Window> {
        let Some(tree) = self.conn.query_tree(self.root).ok().and_then(|c| c.reply().ok()) else { return Vec::new() };
        let mut out = Vec::new();
        for top in tree.children.iter().rev() {
            if self.has_wm_state(*top) {
                out.push(*top);
            } else if let Some(sub) = self.conn.query_tree(*top).ok().and_then(|c| c.reply().ok())
                && let Some(c) = sub.children.iter().rev().find(|c| self.has_wm_state(**c))
            {
                out.push(*c);
            }
        }
        out
    }

    fn has_wm_state(&self, w: Window) -> bool {
        self.conn.get_property(false, w, self.atoms.WM_STATE, self.atoms.WM_STATE, 0, 2).ok().and_then(|c| c.reply().ok()).is_some_and(|r| r.value_len > 0)
    }

    fn windows_phys(&self, decorations: bool) -> Vec<(WindowInfo, Rect)> {
        let active = self.prop_u32s(self.root, self.atoms._NET_ACTIVE_WINDOW, xproto::AtomEnum::WINDOW).first().copied().unwrap_or(0);
        let current_desk = self.prop_u32s(self.root, self.atoms._NET_CURRENT_DESKTOP, xproto::AtomEnum::CARDINAL).first().copied();
        self.client_windows()
            .into_iter()
            .filter(|w| {
                let d = self.prop_u32s(*w, self.atoms._NET_WM_DESKTOP, xproto::AtomEnum::CARDINAL).first().copied();
                on_current_desktop(d, current_desk)
            })
            .filter_map(|w| self.window_info(w, active, decorations))
            .collect()
    }

    /// Window list in logical coordinates (topmost first).
    pub(crate) fn windows_list(&self) -> Result<Vec<WindowInfo>> {
        Ok(self.windows_phys(true).into_iter().map(|(w, _)| w).collect())
    }

    /// Pointer position in logical coordinates.
    pub(crate) fn pointer(&self) -> Option<(i32, i32)> {
        let p = self.conn.query_pointer(self.root).ok()?.reply().ok()?;
        let (x, y) = (p.root_x as i32, p.root_y as i32);
        let on = self.monitors().into_iter().find(|(_, phys)| phys.contains(x, y));
        Some(match on {
            Some((m, phys)) => crate::util::point_to_logical((x, y), phys, m.logical, self.scale),
            None => ((x as f64 / self.scale).floor() as i32, (y as f64 / self.scale).floor() as i32),
        })
    }

    fn pick_point(&self) -> Result<(i32, i32)> {
        // Crosshair cursor from the core cursor font (XC_crosshair = 34).
        let font = self.conn.generate_id()?;
        self.conn.open_font(font, b"cursor")?;
        let cursor = self.conn.generate_id()?;
        self.conn.create_glyph_cursor(cursor, font, font, 34, 35, 0, 0, 0, 0xffff, 0xffff, 0xffff)?;
        let mask = xproto::EventMask::BUTTON_PRESS | xproto::EventMask::BUTTON_RELEASE;
        let g = self.conn.grab_pointer(false, self.root, mask, xproto::GrabMode::ASYNC, xproto::GrabMode::ASYNC, x11rb::NONE, cursor, x11rb::CURRENT_TIME)?.reply()?;
        let cleanup = || -> Result<()> {
            self.conn.ungrab_pointer(x11rb::CURRENT_TIME)?;
            self.conn.ungrab_keyboard(x11rb::CURRENT_TIME)?;
            self.conn.free_cursor(cursor)?;
            self.conn.close_font(font)?;
            self.conn.flush()?;
            Ok(())
        };
        if g.status != xproto::GrabStatus::SUCCESS {
            let _ = cleanup();
            bail!("could not grab the pointer (another program holds it)");
        }
        let _ = self.conn.grab_keyboard(false, self.root, x11rb::CURRENT_TIME, xproto::GrabMode::ASYNC, xproto::GrabMode::ASYNC)?.reply();
        self.conn.flush()?;
        let deadline = Instant::now() + PICK_TIMEOUT;
        let res = loop {
            match self.conn.poll_for_event() {
                Ok(Some(x11rb::protocol::Event::ButtonPress(e))) if e.detail == 1 => break Ok((e.root_x as i32, e.root_y as i32)),
                Ok(Some(x11rb::protocol::Event::ButtonPress(_))) => break Err(anyhow!("capture cancelled")),
                Ok(Some(x11rb::protocol::Event::KeyPress(e))) if e.detail == 9 => break Err(anyhow!("capture cancelled")), // Escape
                Ok(Some(_)) => {}
                Ok(None) => {
                    if Instant::now() > deadline {
                        break Err(anyhow!("no window was picked within {} s", PICK_TIMEOUT.as_secs()));
                    }
                    let fd = std::os::fd::AsRawFd::as_raw_fd(self.conn.stream());
                    crate::util::poll_readable(fd, 200);
                }
                Err(e) => break Err(e.into()),
            }
        };
        if let Err(e) = cleanup() {
            log::warn!("the pointer may still be held after picking a window: {e:#}");
        }
        res
    }
}

/// Frame rectangle from the client rectangle: add the WM frame (`_NET_FRAME_EXTENTS`:
/// left, right, top, bottom) when decorations are wanted, and remove the invisible
/// shadow margins of client-side decorated windows (`_GTK_FRAME_EXTENTS`).
pub(crate) fn frame_rect(client: Rect, frame: Option<&[u32]>, gtk: &[u32]) -> Rect {
    let mut r = client;
    if let Some(ext) = frame
        && ext.len() == 4
    {
        let e: Vec<i32> = ext.iter().map(|v| (*v).min(4096) as i32).collect();
        r = Rect::new(r.x - e[0], r.y - e[2], r.w + e[0] + e[1], r.h + e[2] + e[3]);
    }
    if gtk.len() == 4 {
        let e: Vec<i32> = gtk.iter().map(|v| (*v).min(4096) as i32).collect();
        let inner = Rect::new(r.x + e[0], r.y + e[2], r.w - e[0] - e[1], r.h - e[2] - e[3]);
        if !inner.is_empty() {
            r = inner;
        }
    }
    r
}

/// The class part of `WM_CLASS` ("instance\0Class\0"), else the instance.
pub(crate) fn wm_class_name(raw: &[u8]) -> Option<String> {
    let parts: Vec<&[u8]> = raw.split(|b| *b == 0).filter(|s| !s.is_empty()).collect();
    parts.get(1).or(parts.first()).map(|s| String::from_utf8_lossy(s).into_owned())
}

/// `_NET_WM_DESKTOP` filter: sticky windows (0xFFFFFFFF), windows without the property
/// and window managers without desktops are always visible.
pub(crate) fn on_current_desktop(window_desktop: Option<u32>, current: Option<u32>) -> bool {
    match (window_desktop, current) {
        (Some(0xFFFF_FFFF), _) | (None, _) | (_, None) => true,
        (Some(d), Some(c)) => d == c,
    }
}

/// `clients` (unordered) sorted by their position in `stacking` (topmost first); clients
/// missing from `stacking` go last.
pub(crate) fn order_by(clients: &[u32], stacking: &[u32]) -> Vec<u32> {
    let mut v = clients.to_vec();
    v.sort_by_key(|c| stacking.iter().position(|s| s == c).unwrap_or(usize::MAX));
    v
}

pub(crate) fn scale_rect(r: Rect, s: f64) -> Rect {
    let x0 = (r.x as f64 * s).round() as i32;
    let y0 = (r.y as f64 * s).round() as i32;
    let x1 = (r.right() as f64 * s).round() as i32;
    let y1 = (r.bottom() as f64 * s).round() as i32;
    Rect::new(x0, y0, x1 - x0, y1 - y0)
}

/// Log the scale when it changed (a connection is made for every window list).
fn note_scale(scale: f64, from: &'static str) {
    static LAST: std::sync::Mutex<Option<(f64, &str)>> = std::sync::Mutex::new(None);
    if let Ok(mut last) = LAST.lock()
        && *last != Some((scale, from))
    {
        log::debug!("X11 scale {scale} from {from}");
        *last = Some((scale, from));
    }
}

/// The window scale gpui uses on X11 (see `get_scale_factor` in the gpui Linux backend):
/// `GPUI_X11_SCALE_FACTOR` (a number or `randr`), else `Xft.dpi / 96`, else the RandR DPI of
/// the primary monitor, else 1. With where it came from.
fn scale_factor(conn: &RustConnection, root: Window) -> (f64, &'static str) {
    let randr = || randr_scale(conn, root).map_or((1.0, "nothing (the default)"), |s| (s, "the primary monitor's size (RandR)"));
    match std::env::var("GPUI_X11_SCALE_FACTOR").ok().as_deref().map(str::trim) {
        Some(v) if v.eq_ignore_ascii_case("randr") => return randr(),
        Some(v) if v.parse::<f64>().is_ok_and(|s| s.is_normal() && s > 0.0) => return (v.parse().unwrap_or(1.0), "GPUI_X11_SCALE_FACTOR"),
        _ => {}
    }
    if let Some(dpi) = xft_dpi(conn, root) {
        return (dpi / 96.0, "Xft.dpi");
    }
    randr()
}

fn xft_dpi(conn: &RustConnection, root: Window) -> Option<f64> {
    let r = conn.get_property(false, root, xproto::AtomEnum::RESOURCE_MANAGER, xproto::AtomEnum::STRING, 0, 1 << 20).ok()?.reply().ok()?;
    parse_xft_dpi(&String::from_utf8_lossy(&r.value)).filter(|d| d.is_normal() && *d > 0.0)
}

fn randr_scale(conn: &RustConnection, root: Window) -> Option<f64> {
    let mons = conn.randr_get_monitors(root, true).ok()?.reply().ok()?.monitors;
    let pick = mons.iter().find(|m| m.primary && m.width_in_millimeters > 0).or(mons.iter().find(|m| m.width_in_millimeters > 0 && m.height_in_millimeters > 0))?;
    Some(dpi_factor((pick.width as u32, pick.height as u32), (pick.width_in_millimeters as u64, pick.height_in_millimeters as u64)))
}

/// gpui's DPI → scale rule: quantised to twelfths, at least 1, at most 20.
pub(crate) fn dpi_factor((w, h): (u32, u32), (wmm, hmm): (u64, u64)) -> f64 {
    if wmm == 0 || hmm == 0 {
        return 1.0;
    }
    let ppmm = ((w as f64 * h as f64) / (wmm as f64 * hmm as f64)).sqrt();
    let f = ((ppmm * (12.0 * 25.4 / 96.0)).round() / 12.0).max(1.0);
    if f <= 20.0 { f } else { 1.0 }
}

pub(crate) fn parse_xft_dpi(resources: &str) -> Option<f64> {
    resources.lines().find_map(|l| {
        let (k, v) = l.split_once(':')?;
        (k.trim() == "Xft.dpi").then(|| v.trim().parse().ok()).flatten()
    })
}

pub(crate) fn layout() -> Result<Layout> {
    Ok(X11Backend::new()?.layout_impl())
}

/// Whether a compositing manager runs (`_NET_WM_CM_S<screen>` has an owner): without one,
/// translucent windows render black.
pub(crate) fn compositing_manager_running() -> Result<bool> {
    let (conn, screen) = x11rb::connect(None)?;
    let atom = conn.intern_atom(false, format!("_NET_WM_CM_S{screen}").as_bytes())?.reply()?.atom;
    Ok(conn.get_selection_owner(atom)?.reply()?.owner != x11rb::NONE)
}

impl Backend for X11Backend {
    fn name(&self) -> &'static str {
        "x11"
    }

    fn layout(&self) -> Result<Layout> {
        Ok(self.layout_impl())
    }

    fn capture_monitors(&self, show_cursor: bool) -> Result<Vec<MonitorShot>> {
        // Per monitor: one that can't be read (e.g. a CRTC outside the root window after
        // a mode change) is filled with black instead of failing the grab.
        let results = self.monitors().into_iter().map(|(m, phys)| {
            let r = self.grab(phys, show_cursor);
            (m, r)
        });
        crate::tolerate_failed_outputs(results.collect())
    }

    fn capture_monitor(&self, index: usize, show_cursor: bool) -> Result<MonitorShot> {
        let monitors = self.monitors();
        let n = monitors.len();
        let (monitor, phys) = monitors.into_iter().nth(index).ok_or_else(|| crate::monitor_not_found(index, n))?;
        Ok(MonitorShot { image: self.grab(phys, show_cursor)?, monitor })
    }

    fn capture_active_window(&self, show_cursor: bool, decorations: bool) -> Result<WindowShot> {
        let (info, phys) = self
            .windows_phys(decorations)
            .into_iter()
            .find(|(w, _)| w.active)
            .ok_or_else(|| anyhow!("the window manager reports no active window (_NET_ACTIVE_WINDOW)"))?;
        Ok(WindowShot { image: self.grab(phys, show_cursor)?, info: Some(info), scale: self.scale })
    }

    fn capture_window_interactive(&self, show_cursor: bool, decorations: bool) -> Result<WindowShot> {
        let (x, y) = self.pick_point()?;
        let (info, phys) = self
            .windows_phys(decorations)
            .into_iter()
            .find(|(_, r)| r.contains(x, y))
            .ok_or_else(|| anyhow!("no window under the pointer"))?;
        Ok(WindowShot { image: self.grab(phys, show_cursor)?, info: Some(info), scale: self.scale })
    }

    fn windows(&self) -> Result<Vec<WindowInfo>> {
        self.windows_list()
    }

    fn cursor_position(&self) -> Option<(i32, i32)> {
        self.pointer()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xft() {
        assert_eq!(parse_xft_dpi("Xft.antialias:\t1\nXft.dpi:\t144\n"), Some(144.0));
        assert_eq!(parse_xft_dpi("Xcursor.size: 24"), None);
    }

    #[test]
    fn randr_dpi_matches_gpui() {
        // 27" 4K: ~163 dpi → 20/12.
        assert_eq!(dpi_factor((3840, 2160), (597, 336)), 20.0 / 12.0);
        // 14" 2.8K laptop: ~240 dpi → 2.5.
        assert_eq!(dpi_factor((2880, 1800), (302, 189)), 2.5);
        // 24" 1080p: ~92 dpi → 1.
        assert_eq!(dpi_factor((1920, 1080), (527, 296)), 1.0);
        // Bogus sizes (projectors, VMs) never give a crazy scale.
        assert_eq!(dpi_factor((1920, 1080), (1, 1)), 1.0);
        assert_eq!(dpi_factor((1920, 1080), (0, 0)), 1.0);
    }

    #[test]
    fn frames() {
        let client = Rect::new(100, 100, 400, 300);
        // xfwm4-style frame: 4px borders, 24px title bar.
        assert_eq!(frame_rect(client, Some(&[4, 4, 24, 4]), &[]), Rect::new(96, 76, 408, 328));
        // Without decorations the frame is ignored.
        assert_eq!(frame_rect(client, None, &[]), client);
        // GTK CSD window: 20px invisible shadow on every side.
        assert_eq!(frame_rect(Rect::new(80, 80, 440, 340), Some(&[0, 0, 0, 0]), &[20, 20, 20, 20]), client);
        // Nonsense GTK extents never produce an empty rectangle.
        assert_eq!(frame_rect(client, None, &[400, 400, 0, 0]), client);
    }

    #[test]
    fn ewmh_helpers() {
        assert_eq!(wm_class_name(b"navigator\0Firefox\0").as_deref(), Some("Firefox"));
        assert_eq!(wm_class_name(b"xterm\0").as_deref(), Some("xterm"));
        assert_eq!(wm_class_name(b""), None);
        assert!(on_current_desktop(Some(0xFFFF_FFFF), Some(2)));
        assert!(on_current_desktop(None, Some(2)));
        assert!(on_current_desktop(Some(1), None));
        assert!(!on_current_desktop(Some(1), Some(2)));
        assert_eq!(order_by(&[10, 20, 30], &[30, 99, 10]), vec![30, 10, 20]);
    }

    #[test]
    fn logical_rounding_keeps_edges_aligned() {
        // Two adjacent 1.5x monitors stay adjacent in logical space.
        let a = scale_rect(Rect::new(0, 0, 2561, 1440), 1.0 / 1.5);
        let b = scale_rect(Rect::new(2561, 0, 1920, 1080), 1.0 / 1.5);
        assert_eq!(a.right(), b.x);
    }

    /// Live test against a rootful X server without a window manager (`DISPLAY=:7`,
    /// e.g. a rootful Xwayland): plays the window manager by publishing the EWMH
    /// properties itself, then checks the window list, active-window capture and scale.
    /// Run with `cargo test -p captare-capture -- --ignored live_ewmh`.
    #[test]
    #[ignore]
    fn live_ewmh() {
        use x11rb::wrapper::ConnectionExt as _;
        let b = X11Backend::new().expect("X server");
        let conn = &b.conn;
        let root = b.root;
        let mk = |x: i16, y: i16, w: u16, h: u16, class: &[u8], title: &str, color: u32| -> Window {
            let id = conn.generate_id().unwrap();
            let aux = xproto::CreateWindowAux::new().background_pixel(color).override_redirect(1);
            conn.create_window(x11rb::COPY_DEPTH_FROM_PARENT, id, root, x, y, w, h, 0, xproto::WindowClass::INPUT_OUTPUT, x11rb::COPY_FROM_PARENT, &aux).unwrap();
            conn.change_property8(xproto::PropMode::REPLACE, id, b.atoms.WM_CLASS, xproto::AtomEnum::STRING, class).unwrap();
            conn.change_property8(xproto::PropMode::REPLACE, id, b.atoms._NET_WM_NAME, b.atoms.UTF8_STRING, title.as_bytes()).unwrap();
            conn.change_property32(xproto::PropMode::REPLACE, id, b.atoms._NET_WM_PID, xproto::AtomEnum::CARDINAL, &[4242]).unwrap();
            conn.map_window(id).unwrap();
            id
        };
        let bottom = mk(10, 10, 300, 200, b"term\0XTerm\0", "bottom", 0x00ff0000);
        let top = mk(200, 100, 200, 150, b"navigator\0Firefox\0", "top", 0x0000ff00);
        // A "frame" of 5 px around the top window, as a reparenting WM would report.
        conn.change_property32(xproto::PropMode::REPLACE, top, b.atoms._NET_FRAME_EXTENTS, xproto::AtomEnum::CARDINAL, &[5, 5, 5, 5]).unwrap();
        conn.change_property32(xproto::PropMode::REPLACE, root, b.atoms._NET_CLIENT_LIST_STACKING, xproto::AtomEnum::WINDOW, &[bottom, top]).unwrap();
        conn.change_property32(xproto::PropMode::REPLACE, root, b.atoms._NET_ACTIVE_WINDOW, xproto::AtomEnum::WINDOW, &[top]).unwrap();
        conn.sync().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(200));

        let s = b.scale;
        let l = |r: Rect| scale_rect(r, 1.0 / s);
        let w = b.windows_list().unwrap();
        assert_eq!(w.iter().map(|w| w.title.as_str()).collect::<Vec<_>>(), ["top", "bottom"]);
        assert_eq!(w[0].app_id, "Firefox");
        assert!(w[0].active && !w[1].active);
        assert_eq!(w[0].pid, Some(4242));
        assert_eq!(w[0].logical, l(Rect::new(195, 95, 210, 160)));
        assert_eq!(w[1].logical, l(Rect::new(10, 10, 300, 200)));

        let shot = b.capture_active_window(false, false).unwrap();
        assert_eq!((shot.image.width(), shot.image.height()), (200, 150));
        let px = shot.image.get_pixel(100, 75).0;
        assert_eq!(&px[..3], &[0, 255, 0], "active window content");
        let shots = b.capture_monitors(false).unwrap();
        assert!(!shots.is_empty());
        let p = shots[0].image.get_pixel(20, 20).0;
        assert_eq!(&p[..3], &[255, 0, 0], "screen content");

        conn.delete_property(root, b.atoms._NET_CLIENT_LIST_STACKING).unwrap();
        conn.delete_property(root, b.atoms._NET_ACTIVE_WINDOW).unwrap();
        conn.destroy_window(top).unwrap();
        conn.destroy_window(bottom).unwrap();
        conn.sync().unwrap();
    }
}
