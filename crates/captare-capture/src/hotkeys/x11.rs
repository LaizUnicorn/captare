//! X11 global hotkeys via `XGrabKey` on the root window.

use std::collections::HashMap;
use std::os::fd::AsRawFd;
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

use anyhow::{anyhow, Context, Result};
use x11rb::connection::Connection as _;
use x11rb::protocol::xproto::{ConnectionExt as _, GrabMode, ModMask, Window};
use x11rb::protocol::Event;
use x11rb::rust_connection::RustConnection;

use super::{parse_bindings, Binding, Callback};

const SHIFT: u16 = 1;
const LOCK: u16 = 2;
const CONTROL: u16 = 4;
const MOD1: u16 = 8; // Alt
const MOD2: u16 = 16; // NumLock
const MOD4: u16 = 64; // Super
const IGNORED: [u16; 4] = [0, LOCK, MOD2, LOCK | MOD2];

enum Cmd {
    Rebind(Vec<Binding>, mpsc::Sender<Result<()>>),
    Stop,
}

pub(crate) struct X11Hotkeys {
    tx: mpsc::Sender<Cmd>,
    /// Wakes the hotkey thread for a command (it sleeps until a key or a command).
    wake: Arc<crate::util::WakePipe>,
    ended: super::Ended,
}

impl Drop for X11Hotkeys {
    fn drop(&mut self) {
        let _ = self.tx.send(Cmd::Stop);
        self.wake.wake();
        // The next registration may want the same keys.
        self.ended.wait();
    }
}

impl X11Hotkeys {
    pub fn start(bindings: Vec<Binding>, cb: Callback) -> Result<X11Hotkeys> {
        let (conn, screen) = x11rb::connect(None).context("connecting to X server")?;
        let root = conn.setup().roots[screen].root;
        let (tx, rx) = mpsc::channel();
        let (ready_tx, ready_rx) = mpsc::channel();
        let wake = Arc::new(crate::util::WakePipe::new().context("creating the hotkey thread's wake-up pipe")?);
        let woken = wake.clone();
        let (running, ended) = super::Ended::new();
        std::thread::Builder::new().name("captare-x11-hotkeys".into()).spawn(move || {
            let _running = running;
            let mut grabs = HashMap::new();
            let r = grab_all(&conn, root, &bindings, &mut grabs);
            let _ = ready_tx.send(r);
            event_loop(conn, root, grabs, cb, rx, &woken);
        })?;
        ready_rx.recv().map_err(|_| anyhow!("hotkey thread died"))??;
        Ok(X11Hotkeys { tx, wake, ended })
    }

    pub fn rebind(&self, bindings: Vec<Binding>) -> Result<()> {
        let (tx, rx) = mpsc::channel();
        self.tx.send(Cmd::Rebind(bindings, tx)).map_err(|_| anyhow!("hotkey thread gone"))?;
        self.wake.wake();
        rx.recv().map_err(|_| anyhow!("hotkey thread gone"))?
    }
}

type Grabs = HashMap<(u8, u16), String>;

/// Accelerators the last grab couldn't take (held by another client).
static UNAVAILABLE: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

pub(crate) fn unavailable_keys() -> Vec<String> {
    UNAVAILABLE.lock().map(|v| v.clone()).unwrap_or_default()
}

fn keycode_for(conn: &RustConnection, keysym: u32) -> Option<u8> {
    let setup = conn.setup();
    let (min, max) = (setup.min_keycode, setup.max_keycode);
    let map = conn.get_keyboard_mapping(min, max - min + 1).ok()?.reply().ok()?;
    let per = map.keysyms_per_keycode as usize;
    map.keysyms
        .chunks(per.max(1))
        .position(|syms| syms.contains(&keysym))
        .map(|i| min + i as u8)
}

fn grab_all(conn: &RustConnection, root: Window, bindings: &[Binding], grabs: &mut Grabs) -> Result<()> {
    let mut failed = Vec::new();
    let mut taken = Vec::new();
    for (b, acc) in parse_bindings(bindings) {
        let Some(acc) = acc else { continue };
        let Some(code) = acc.keysym().and_then(|k| keycode_for(conn, k)) else {
            failed.push(format!("{} (no keycode)", b.accelerator));
            continue;
        };
        let mut mods = 0u16;
        if acc.mods.shift {
            mods |= SHIFT;
        }
        if acc.mods.ctrl {
            mods |= CONTROL;
        }
        if acc.mods.alt {
            mods |= MOD1;
        }
        if acc.mods.meta {
            mods |= MOD4;
        }
        let mut ok = true;
        for ign in IGNORED {
            let r = conn
                .grab_key(false, root, ModMask::from(mods | ign), code, GrabMode::ASYNC, GrabMode::ASYNC)
                .map_err(anyhow::Error::from)
                .and_then(|c| c.check().map_err(anyhow::Error::from));
            if let Err(e) = r {
                log::debug!("grabbing {} (key code {code}, modifiers {:#x}) failed: {e:#}", b.accelerator, mods | ign);
                ok = false;
            }
        }
        if ok {
            log::debug!("hotkey {} (key code {code}) registered for {}", b.accelerator, b.id);
            grabs.insert((code, mods), b.id.clone());
        } else {
            // Release the variants that did succeed so the key isn't half-grabbed.
            for ign in IGNORED {
                let _ = conn.ungrab_key(code, root, ModMask::from(mods | ign));
            }
            failed.push(format!("{} (already grabbed by another client)", b.accelerator));
            taken.push(b.accelerator.clone());
        }
    }
    if let Ok(mut u) = UNAVAILABLE.lock() {
        *u = taken;
    }
    conn.flush()?;
    if !failed.is_empty() {
        log::warn!("some X11 hotkeys could not be registered: {}", failed.join(", "));
    }
    Ok(())
}

fn ungrab_all(conn: &RustConnection, root: Window, grabs: &mut Grabs) {
    for ((code, mods), _) in grabs.drain() {
        for ign in IGNORED {
            let _ = conn.ungrab_key(code, root, ModMask::from(mods | ign));
        }
    }
    // Answered once the server has let go of the keys.
    let _ = conn.get_input_focus().map(|c| c.reply());
}

fn event_loop(conn: RustConnection, root: Window, mut grabs: Grabs, cb: Callback, rx: mpsc::Receiver<Cmd>, wake: &crate::util::WakePipe) {
    let fd = conn.stream().as_raw_fd();
    let mut last: Option<(String, Instant)> = None;
    loop {
        loop {
            match rx.try_recv() {
                Ok(Cmd::Rebind(b, reply)) => {
                    ungrab_all(&conn, root, &mut grabs);
                    let _ = reply.send(grab_all(&conn, root, &b, &mut grabs));
                }
                Ok(Cmd::Stop) | Err(mpsc::TryRecvError::Disconnected) => {
                    ungrab_all(&conn, root, &mut grabs);
                    return;
                }
                Err(mpsc::TryRecvError::Empty) => break,
            }
        }
        loop {
            let ev = match conn.poll_for_event() {
                Ok(Some(e)) => e,
                Ok(None) => break,
                Err(e) => {
                    log::error!("X11 hotkey connection lost: {e}");
                    return;
                }
            };
            if let Event::KeyPress(k) = ev {
                let state = u16::from(k.state) & (SHIFT | CONTROL | MOD1 | MOD4);
                if let Some(id) = grabs.get(&(k.detail, state)) {
                    // Debounce key auto-repeat.
                    let repeat = last.as_ref().is_some_and(|(l, t)| l == id && t.elapsed() < Duration::from_millis(300));
                    last = Some((id.clone(), Instant::now()));
                    if !repeat {
                        let (cb, id) = (cb.clone(), id.clone());
                        std::thread::spawn(move || cb(id));
                    }
                }
            }
        }
        // Asleep until a key comes or a command wakes it. Only now: replies read while
        // grabbing may have queued events that the socket no longer shows.
        wake.wait(fd);
    }
}
