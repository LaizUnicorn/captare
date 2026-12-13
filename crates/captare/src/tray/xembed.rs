//! XEmbed system tray icon (freedesktop System Tray Protocol, `_NET_SYSTEM_TRAY_S<n>`)
//! for X11 panels without StatusNotifierItem support: i3bar, polybar, tint2, lxpanel,
//! stalonetray, trayer, Qtile's `Systray`, older MATE/Xfce notification areas.
//!
//! A thread owns a small window, asks the tray manager to dock it, draws the icon on
//! expose and turns clicks into commands; a right click opens Captare's own menu in a
//! popup window ([`crate::ui::tray_menu`]). When the manager goes away (panel restart)
//! the icon docks again into the next one.

use std::os::fd::AsRawFd;
use std::sync::mpsc;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use x11rb::connection::Connection as _;
use x11rb::protocol::Event;
use x11rb::protocol::xproto::{
    self, Atom, AtomEnum, ClientMessageEvent, ColormapAlloc, ConnectionExt as _, CreateWindowAux, EventMask, ImageFormat, PropMode, Visualid, Window, WindowClass,
};
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;

use crate::command::{Command, Commands};

const SYSTEM_TRAY_REQUEST_DOCK: u32 = 0;
const XEMBED_MAPPED: u32 = 1;

enum Msg {
    Mono(Option<[u8; 3]>),
    Recording(bool),
    Redraw,
    /// The handle was dropped: remove the icon.
    Remove,
}

/// A running XEmbed icon; dropping it removes the icon.
pub struct XEmbedTray {
    tx: mpsc::Sender<Msg>,
    /// Wakes the icon's thread for a message (it sleeps until the X server or a message).
    wake: std::sync::Arc<captare_capture::WakePipe>,
}

impl XEmbedTray {
    fn send(&self, m: Msg) {
        let _ = self.tx.send(m);
        self.wake.wake();
    }

    pub fn set_mono(&self, mono: Option<[u8; 3]>) {
        self.send(Msg::Mono(mono));
    }

    pub fn set_recording(&self, on: bool) {
        self.send(Msg::Recording(on));
    }

    pub fn redraw(&self) {
        self.send(Msg::Redraw);
    }
}

impl Drop for XEmbedTray {
    fn drop(&mut self) {
        self.send(Msg::Remove);
    }
}

struct Atoms {
    selection: Atom,
    opcode: Atom,
    visual: Atom,
    manager: Atom,
    xembed_info: Atom,
    net_wm_name: Atom,
    utf8: Atom,
}

impl Atoms {
    fn new(conn: &RustConnection, screen: usize) -> Result<Atoms> {
        let a = |n: &str| -> Result<Atom> { Ok(conn.intern_atom(false, n.as_bytes())?.reply()?.atom) };
        Ok(Atoms {
            selection: a(&format!("_NET_SYSTEM_TRAY_S{screen}"))?,
            opcode: a("_NET_SYSTEM_TRAY_OPCODE")?,
            visual: a("_NET_SYSTEM_TRAY_VISUAL")?,
            manager: a("MANAGER")?,
            xembed_info: a("_XEMBED_INFO")?,
            net_wm_name: a("_NET_WM_NAME")?,
            utf8: a("UTF8_STRING")?,
        })
    }
}

/// Whether an X11 system tray manager is running (cheap; for the "tray appeared" probe).
pub fn manager_present() -> bool {
    (|| -> Result<bool> {
        if std::env::var_os("DISPLAY").is_none() {
            return Ok(false);
        }
        let (conn, screen) = x11rb::connect(None)?;
        let atoms = Atoms::new(&conn, screen)?;
        Ok(conn.get_selection_owner(atoms.selection)?.reply()?.owner != x11rb::NONE)
    })()
    .unwrap_or(false)
}

/// Dock an icon into the X11 system tray. Fails when no tray manager is running.
pub fn spawn(commands: Commands, mono: Option<[u8; 3]>, recording: bool) -> Result<XEmbedTray> {
    let (conn, screen) = x11rb::connect(None).context("connecting to the X server")?;
    let atoms = Atoms::new(&conn, screen)?;
    let manager = conn.get_selection_owner(atoms.selection)?.reply()?.owner;
    if manager == x11rb::NONE {
        bail!("no X11 system tray (no _NET_SYSTEM_TRAY_S{screen} owner)");
    }
    let (tx, rx) = mpsc::channel();
    let (ready_tx, ready_rx) = mpsc::channel();
    let wake = std::sync::Arc::new(captare_capture::WakePipe::new().context("creating the tray thread's wake-up pipe")?);
    let woken = wake.clone();
    std::thread::Builder::new().name("captare-xembed".into()).spawn(move || {
        let mut icon = match Icon::new(conn, screen, atoms, manager, mono, recording) {
            Ok(i) => {
                let _ = ready_tx.send(Ok(()));
                i
            }
            Err(e) => {
                let _ = ready_tx.send(Err(e));
                return;
            }
        };
        if let Err(e) = icon.run(&commands, rx, &woken) {
            log::warn!("X11 tray icon stopped: {e:#}");
        }
    })?;
    ready_rx.recv_timeout(Duration::from_secs(5)).map_err(|_| anyhow!("the X11 tray icon did not start"))??;
    log::info!("tray icon: XEmbed system tray");
    Ok(XEmbedTray { tx, wake })
}

struct Icon {
    conn: RustConnection,
    screen: usize,
    atoms: Atoms,
    manager: Window,
    win: Window,
    gc: u32,
    /// 32-bit ARGB visual (the tray composites us) or the parent's (we blend over the
    /// panel background ourselves).
    argb: bool,
    depth: u8,
    size: (u16, u16),
    mono: Option<[u8; 3]>,
    recording: bool,
}

impl Icon {
    fn new(conn: RustConnection, screen: usize, atoms: Atoms, manager: Window, mono: Option<[u8; 3]>, recording: bool) -> Result<Icon> {
        let root = conn.setup().roots[screen].root;
        // The manager may ask for a visual (usually 32-bit ARGB when compositing).
        let wanted: Option<Visualid> =
            conn.get_property(false, manager, atoms.visual, AtomEnum::VISUALID, 0, 1).ok().and_then(|c| c.reply().ok()).and_then(|r| r.value32().and_then(|mut v| v.next()));
        let argb_visual = wanted.and_then(|id| conn.setup().roots[screen].allowed_depths.iter().find(|d| d.depth == 32 && d.visuals.iter().any(|v| v.visual_id == id)).map(|_| id));
        let win = conn.generate_id()?;
        let events = EventMask::EXPOSURE | EventMask::STRUCTURE_NOTIFY | EventMask::BUTTON_PRESS | EventMask::BUTTON_RELEASE;
        let (argb, depth) = if let Some(visual) = argb_visual {
            let cmap = conn.generate_id()?;
            conn.create_colormap(ColormapAlloc::NONE, cmap, root, visual)?;
            let aux = CreateWindowAux::new().background_pixel(0).border_pixel(0).colormap(cmap).event_mask(events);
            conn.create_window(32, win, root, 0, 0, 24, 24, 0, WindowClass::INPUT_OUTPUT, visual, &aux)?;
            (true, 32)
        } else {
            // ParentRelative: the panel's background shows through; we blend onto it.
            let aux = CreateWindowAux::new().background_pixmap(xproto::BackPixmap::PARENT_RELATIVE).event_mask(events);
            conn.create_window(x11rb::COPY_DEPTH_FROM_PARENT, win, root, 0, 0, 24, 24, 0, WindowClass::INPUT_OUTPUT, x11rb::COPY_FROM_PARENT, &aux)?;
            (false, conn.setup().roots[screen].root_depth)
        };
        conn.change_property32(PropMode::REPLACE, win, atoms.xembed_info, atoms.xembed_info, &[0, XEMBED_MAPPED])?;
        conn.change_property8(PropMode::REPLACE, win, AtomEnum::WM_CLASS, AtomEnum::STRING, b"captare\0Captare\0")?;
        conn.change_property8(PropMode::REPLACE, win, atoms.net_wm_name, atoms.utf8, b"Captare")?;
        conn.change_property8(PropMode::REPLACE, win, AtomEnum::WM_NAME, AtomEnum::STRING, b"Captare")?;
        let gc = conn.generate_id()?;
        conn.create_gc(gc, win, &xproto::CreateGCAux::new())?;
        // Hear about the root's MANAGER announcements (a new tray after a panel restart).
        conn.change_window_attributes(root, &xproto::ChangeWindowAttributesAux::new().event_mask(EventMask::STRUCTURE_NOTIFY))?;
        let icon = Icon { conn, screen, atoms, manager, win, gc, argb, depth, size: (24, 24), mono, recording };
        icon.dock()?;
        Ok(icon)
    }

    fn dock(&self) -> Result<()> {
        // Know when this manager goes away.
        self.conn.change_window_attributes(self.manager, &xproto::ChangeWindowAttributesAux::new().event_mask(EventMask::STRUCTURE_NOTIFY))?;
        let ev = ClientMessageEvent::new(32, self.manager, self.atoms.opcode, [x11rb::CURRENT_TIME, SYSTEM_TRAY_REQUEST_DOCK, self.win, 0, 0]);
        self.conn.send_event(false, self.manager, EventMask::NO_EVENT, ev)?;
        self.conn.flush()?;
        Ok(())
    }

    fn run(&mut self, commands: &Commands, rx: mpsc::Receiver<Msg>, wake: &captare_capture::WakePipe) -> Result<()> {
        let fd = self.conn.stream().as_raw_fd();
        loop {
            loop {
                match rx.try_recv() {
                    Ok(Msg::Mono(m)) => {
                        self.mono = m;
                        self.draw()?;
                    }
                    Ok(Msg::Recording(r)) => {
                        self.recording = r;
                        self.draw()?;
                    }
                    Ok(Msg::Redraw) => self.draw()?,
                    Err(mpsc::TryRecvError::Empty) => break,
                    // The handle was dropped: remove the icon.
                    Ok(Msg::Remove) | Err(mpsc::TryRecvError::Disconnected) => {
                        let _ = self.conn.destroy_window(self.win);
                        let _ = self.conn.flush();
                        return Ok(());
                    }
                }
            }
            while let Some(ev) = self.conn.poll_for_event()? {
                self.handle(ev, commands)?;
            }
            // Asleep until the X server sends something or a message wakes it. Only after
            // taking the events: replies read meanwhile may have queued some.
            wake.wait(fd);
        }
    }

    fn handle(&mut self, ev: Event, commands: &Commands) -> Result<()> {
        match ev {
            Event::Expose(e) if e.window == self.win && e.count == 0 => self.draw()?,
            Event::ConfigureNotify(e) if e.window == self.win => {
                if (e.width, e.height) != self.size {
                    self.size = (e.width.max(1), e.height.max(1));
                    self.draw()?;
                }
            }
            // A click: the release, so a menu opened by it isn't closed by the release.
            Event::ButtonRelease(e) if e.event == self.win => match e.detail {
                1 if self.recording => commands.send(Command::run(captare_core::HotkeyAction::StopRecording)),
                1 => commands.send(Command::TrayClick),
                2 => commands.send(Command::TrayMiddleClick),
                3 => commands.send(Command::TrayMenu { x: i32::from(e.root_x), y: i32::from(e.root_y) }),
                _ => {}
            },
            Event::DestroyNotify(e) if e.window == self.manager => {
                log::info!("the X11 system tray went away; waiting for a new one");
                self.manager = x11rb::NONE;
            }
            Event::ClientMessage(e) if e.type_ == self.atoms.manager && e.data.as_data32()[1] == self.atoms.selection => {
                let owner = self.conn.get_selection_owner(self.atoms.selection)?.reply()?.owner;
                if owner != x11rb::NONE {
                    self.manager = owner;
                    // Back to the root before docking again.
                    let root = self.conn.setup().roots[self.screen].root;
                    self.conn.unmap_window(self.win)?;
                    self.conn.reparent_window(self.win, root, 0, 0)?;
                    self.dock()?;
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn draw(&self) -> Result<()> {
        let (w, h) = self.size;
        let side = u32::from(w.min(h)).clamp(8, 256);
        let img = crate::icon::tray_image(side, self.recording, self.mono);
        let (ox, oy) = ((u32::from(w) - side.min(u32::from(w))) / 2, (u32::from(h) - side.min(u32::from(h))) / 2);
        let setup = self.conn.setup();
        let bpp = setup.pixmap_formats.iter().find(|f| f.depth == self.depth).map(|f| f.bits_per_pixel).unwrap_or(0);
        if bpp != 32 {
            log::debug!("XEmbed icon: unsupported pixel format ({bpp} bpp at depth {})", self.depth);
            return Ok(());
        }
        let msb = setup.image_byte_order == xproto::ImageOrder::MSB_FIRST;
        // Start from what's behind the icon: transparent (ARGB) or the panel background.
        let mut data = if self.argb {
            vec![0u8; side as usize * side as usize * 4]
        } else {
            self.conn.clear_area(false, self.win, 0, 0, 0, 0)?;
            match self.conn.get_image(ImageFormat::Z_PIXMAP, self.win, ox as i16, oy as i16, side as u16, side as u16, !0)?.reply() {
                Ok(r) if r.data.len() == side as usize * side as usize * 4 => r.data,
                _ => vec![0u8; side as usize * side as usize * 4],
            }
        };
        for (i, p) in img.pixels().enumerate() {
            let a = u32::from(p[3]);
            let px = &mut data[i * 4..i * 4 + 4];
            // Pixel bytes in memory order: B G R A (LSB first) or A R G B (MSB first).
            let (bi, gi, ri, ai) = if msb { (3, 2, 1, 0) } else { (0, 1, 2, 3) };
            let blend = |src: u8, dst: u8| ((u32::from(src) * a + u32::from(dst) * (255 - a)) / 255) as u8;
            if self.argb {
                // Premultiplied ARGB over transparent.
                px[bi] = (u32::from(p[2]) * a / 255) as u8;
                px[gi] = (u32::from(p[1]) * a / 255) as u8;
                px[ri] = (u32::from(p[0]) * a / 255) as u8;
                px[ai] = p[3];
            } else {
                px[bi] = blend(p[2], px[bi]);
                px[gi] = blend(p[1], px[gi]);
                px[ri] = blend(p[0], px[ri]);
            }
        }
        if self.argb {
            self.conn.clear_area(false, self.win, 0, 0, 0, 0)?;
        }
        self.conn.put_image(ImageFormat::Z_PIXMAP, self.win, self.gc, side as u16, side as u16, ox as i16, oy as i16, 0, self.depth, &data)?;
        self.conn.flush()?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use x11rb::connection::Connection as _;
    use x11rb::protocol::Event;
    use x11rb::protocol::xproto::{ConnectionExt as _, CreateWindowAux, EventMask, WindowClass};

    /// Plays a minimal tray manager on `$DISPLAY` and checks that the icon docks, and
    /// that a right click turns into a `TrayMenu` command. Needs an X server of its own
    /// (it takes the tray selection), e.g. `Xwayland :97 -geometry 640x480 &` then
    /// `DISPLAY=:97 cargo test -p captare xembed -- --ignored`.
    #[test]
    #[ignore]
    fn docks_into_a_tray_manager() {
        let (conn, screen) = x11rb::connect(None).expect("X server");
        let root = conn.setup().roots[screen].root;
        let atom = |n: &str| conn.intern_atom(false, n.as_bytes()).unwrap().reply().unwrap().atom;
        let (sel, opcode) = (atom(&format!("_NET_SYSTEM_TRAY_S{screen}")), atom("_NET_SYSTEM_TRAY_OPCODE"));
        let mgr = conn.generate_id().unwrap();
        conn.create_window(0, mgr, root, 0, 0, 200, 30, 0, WindowClass::INPUT_OUTPUT, 0, &CreateWindowAux::new().event_mask(EventMask::SUBSTRUCTURE_NOTIFY)).unwrap();
        conn.set_selection_owner(mgr, sel, x11rb::CURRENT_TIME).unwrap();
        conn.flush().unwrap();
        assert!(super::manager_present());

        let (tx, mut rx) = futures::channel::mpsc::unbounded();
        let tray = super::spawn(crate::command::Commands::new(tx), Some([255, 255, 255]), false).expect("icon starts");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let icon = loop {
            assert!(std::time::Instant::now() < deadline, "no dock request");
            if let Some(Event::ClientMessage(e)) = conn.poll_for_event().unwrap()
                && e.type_ == opcode
            {
                let d = e.data.as_data32();
                assert_eq!(d[1], super::SYSTEM_TRAY_REQUEST_DOCK);
                break d[2];
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        };
        // Embed it like a tray does, then right-click it.
        conn.reparent_window(icon, mgr, 4, 4).unwrap();
        conn.map_window(icon).unwrap();
        conn.flush().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(200));
        let release = x11rb::protocol::xproto::ButtonPressEvent {
            response_type: x11rb::protocol::xproto::BUTTON_RELEASE_EVENT,
            detail: 3,
            sequence: 0,
            time: 0,
            root,
            event: icon,
            child: 0,
            root_x: 10,
            root_y: 12,
            event_x: 6,
            event_y: 8,
            state: 0u16.into(),
            same_screen: true,
        };
        conn.send_event(false, icon, EventMask::BUTTON_RELEASE, release).unwrap();
        conn.flush().unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        loop {
            assert!(std::time::Instant::now() < deadline, "no TrayMenu command");
            if let Ok((cmd, _, _)) = rx.try_recv() {
                assert!(matches!(cmd, crate::command::Command::TrayMenu { x: 10, y: 12 }), "{cmd:?}");
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        drop(tray);
    }
}
