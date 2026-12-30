//! Minimal X11 CLIPBOARD owner and reader with INCR support.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Context, Result};
use x11rb::connection::{Connection as _, RequestConnection as _};
use x11rb::protocol::xproto::{self, Atom, AtomEnum, ConnectionExt as _, EventMask, PropMode, Window, WindowClass};
use x11rb::protocol::Event;
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;

/// Generation counter: the serving thread exits when a newer `set` happened.
static GENERATION: Mutex<u64> = Mutex::new(0);

fn atom(conn: &RustConnection, name: &str) -> Result<Atom> {
    Ok(conn.intern_atom(false, name.as_bytes())?.reply()?.atom)
}

fn helper_window(conn: &RustConnection, screen: usize) -> Result<Window> {
    let root = conn.setup().roots[screen].root;
    let win = conn.generate_id()?;
    conn.create_window(
        x11rb::COPY_DEPTH_FROM_PARENT,
        win,
        root,
        0,
        0,
        1,
        1,
        0,
        WindowClass::INPUT_ONLY,
        x11rb::COPY_FROM_PARENT,
        &xproto::CreateWindowAux::new().event_mask(EventMask::PROPERTY_CHANGE),
    )?;
    Ok(win)
}

/// Everything [`serve`] needs once the selection is ours.
struct Owned {
    conn: RustConnection,
    win: Window,
    clipboard: Atom,
    targets: Atom,
    incr: Atom,
    data: HashMap<Atom, Vec<u8>>,
    generation: u64,
}

impl Owned {
    fn serve(&self) -> Result<()> {
        serve(&self.conn, self.win, self.clipboard, self.targets, self.incr, &self.data, self.generation)
    }
}

/// Take the CLIPBOARD selection with these entries.
fn own(entries: Vec<(String, Vec<u8>)>) -> Result<Owned> {
    log::debug!("clipboard (X11): offering {}", super::entries_text(&entries));
    let (conn, screen) = x11rb::connect(None).context("connecting to X server")?;
    let win = helper_window(&conn, screen)?;
    let clipboard = atom(&conn, "CLIPBOARD")?;
    let targets_atom = atom(&conn, "TARGETS")?;
    let incr = atom(&conn, "INCR")?;
    let mut data: HashMap<Atom, Vec<u8>> = HashMap::new();
    for (name, bytes) in entries {
        data.insert(atom(&conn, &name)?, bytes);
    }
    conn.set_selection_owner(win, clipboard, x11rb::CURRENT_TIME)?;
    let owner = conn.get_selection_owner(clipboard)?.reply()?.owner;
    if owner != win {
        bail!("could not acquire X11 clipboard ownership");
    }
    conn.flush()?;
    let generation = {
        let mut g = GENERATION.lock().unwrap();
        *g += 1;
        *g
    };
    Ok(Owned { conn, win, clipboard, targets: targets_atom, incr, data, generation })
}

pub(super) fn set(entries: Vec<(String, Vec<u8>)>) -> Result<()> {
    let owned = own(entries)?;
    std::thread::Builder::new().name("captare-x11-clipboard".into()).spawn(move || {
        if let Err(e) = owned.serve() {
            log::debug!("X11 clipboard server stopped: {e:#}");
        }
    })?;
    Ok(())
}

pub(super) fn serve_blocking(entries: Vec<(String, Vec<u8>)>, ready: impl FnOnce()) -> Result<()> {
    let owned = own(entries)?;
    ready();
    owned.serve()
}

struct IncrTransfer {
    target: Atom,
    data_atom: Atom,
    offset: usize,
    started: Instant,
}

fn serve(
    conn: &RustConnection,
    win: Window,
    clipboard: Atom,
    targets_atom: Atom,
    incr: Atom,
    data: &HashMap<Atom, Vec<u8>>,
    generation: u64,
) -> Result<()> {
    let chunk = (conn.maximum_request_bytes() / 4).clamp(4096, 1 << 20);
    let mut transfers: HashMap<(Window, Atom), IncrTransfer> = HashMap::new();
    let mut lost = false;
    loop {
        if transfers.is_empty() && (lost || *GENERATION.lock().unwrap() != generation) {
            return Ok(());
        }
        // With a transfer open, look in between: its program may be gone and send nothing.
        let ev = if transfers.is_empty() {
            Some(conn.wait_for_event()?)
        } else {
            match conn.poll_for_event()? {
                None => {
                    use std::os::fd::AsRawFd;
                    crate::util::poll_readable(conn.stream().as_raw_fd(), 1000);
                    conn.poll_for_event()?
                }
                e => e,
            }
        };
        match ev {
            Some(Event::SelectionClear(e)) if e.selection == clipboard => {
                log::debug!("clipboard (X11): another program has it now");
                lost = true;
            }
            Some(Event::SelectionRequest(req)) => {
                let property = if req.property == x11rb::NONE { req.target } else { req.property };
                let mut ok = true;
                if req.target == targets_atom {
                    let mut list: Vec<u32> = data.keys().copied().collect();
                    list.push(targets_atom);
                    conn.change_property32(PropMode::REPLACE, req.requestor, property, AtomEnum::ATOM, &list)?;
                } else if let Some(bytes) = data.get(&req.target) {
                    if bytes.len() > chunk {
                        conn.change_window_attributes(
                            req.requestor,
                            &xproto::ChangeWindowAttributesAux::new().event_mask(EventMask::PROPERTY_CHANGE),
                        )?;
                        conn.change_property32(PropMode::REPLACE, req.requestor, property, incr, &[bytes.len() as u32])?;
                        transfers.insert(
                            (req.requestor, property),
                            IncrTransfer { target: req.target, data_atom: req.target, offset: 0, started: Instant::now() },
                        );
                    } else {
                        conn.change_property8(PropMode::REPLACE, req.requestor, property, req.target, bytes)?;
                    }
                } else {
                    log::debug!("clipboard (X11): a program asked for a format that is not offered");
                    ok = false;
                }
                let notify = xproto::SelectionNotifyEvent {
                    response_type: xproto::SELECTION_NOTIFY_EVENT,
                    sequence: 0,
                    time: req.time,
                    requestor: req.requestor,
                    selection: req.selection,
                    target: req.target,
                    property: if ok { property } else { x11rb::NONE },
                };
                conn.send_event(false, req.requestor, EventMask::NO_EVENT, notify)?;
                conn.flush()?;
            }
            Some(Event::PropertyNotify(e)) if e.state == xproto::Property::DELETE => {
                if let Some(t) = transfers.get_mut(&(e.window, e.atom)) {
                    let bytes = &data[&t.data_atom];
                    let end = (t.offset + chunk).min(bytes.len());
                    conn.change_property8(PropMode::REPLACE, e.window, e.atom, t.target, &bytes[t.offset..end])?;
                    conn.flush()?;
                    if t.offset == bytes.len() {
                        transfers.remove(&(e.window, e.atom));
                    } else {
                        t.offset = end;
                        t.started = Instant::now();
                    }
                }
            }
            _ => {}
        }
        // Drop stalled transfers (requestor vanished).
        let running = transfers.len();
        transfers.retain(|_, t| t.started.elapsed() < Duration::from_secs(30));
        if transfers.len() < running {
            log::warn!("clipboard (X11): {} transfer(s) to other programs given up after 30 s", running - transfers.len());
        }
        let _ = win;
    }
}

pub(super) fn get(mimes: &[&str], limit: usize) -> Result<Option<(String, Vec<u8>)>> {
    let (conn, screen) = x11rb::connect(None).context("connecting to X server")?;
    let win = helper_window(&conn, screen)?;
    let clipboard = atom(&conn, "CLIPBOARD")?;
    if conn.get_selection_owner(clipboard)?.reply()?.owner == x11rb::NONE {
        return Ok(None);
    }
    let targets = atom(&conn, "TARGETS")?;
    let prop = atom(&conn, "CAPTARE_SEL")?;
    let incr = atom(&conn, "INCR")?;
    let available = convert(&conn, win, clipboard, targets, prop, incr, 1 << 16)?
        .map(|d| d.as_chunks::<4>().0.iter().map(|c| u32::from_ne_bytes([c[0], c[1], c[2], c[3]])).collect::<Vec<_>>())
        .unwrap_or_default();
    log::debug!("clipboard (X11): {} format(s) offered", available.len());
    for m in mimes {
        let a = atom(&conn, m)?;
        if !available.contains(&a) {
            continue;
        }
        if let Some(d) = convert(&conn, win, clipboard, a, prop, incr, limit)? {
            let _ = conn.destroy_window(win);
            return Ok(Some((m.to_string(), d)));
        }
    }
    let _ = conn.destroy_window(win);
    Ok(None)
}

fn convert(conn: &RustConnection, win: Window, sel: Atom, target: Atom, prop: Atom, incr: Atom, limit: usize) -> Result<Option<Vec<u8>>> {
    conn.convert_selection(win, sel, target, prop, x11rb::CURRENT_TIME)?;
    conn.flush()?;
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        match wait_event(conn, deadline)? {
            Event::SelectionNotify(e) if e.requestor == win => {
                if e.property == x11rb::NONE {
                    return Ok(None);
                }
                break;
            }
            _ => {}
        }
    }
    let r = conn.get_property(true, win, prop, AtomEnum::ANY, 0, u32::MAX / 4)?.reply()?;
    if r.type_ != incr {
        if r.value.len() > limit {
            bail!("clipboard content too large");
        }
        return Ok(Some(r.value));
    }
    // INCR: read chunks until a zero-length property arrives.
    let mut out = Vec::new();
    loop {
        match wait_event(conn, deadline + Duration::from_secs(27))? {
            Event::PropertyNotify(e) if e.window == win && e.atom == prop && e.state == xproto::Property::NEW_VALUE => {
                let r = conn.get_property(true, win, prop, AtomEnum::ANY, 0, u32::MAX / 4)?.reply()?;
                if r.value.is_empty() {
                    return Ok(Some(out));
                }
                out.extend_from_slice(&r.value);
                if out.len() > limit {
                    bail!("clipboard content too large");
                }
            }
            _ => {}
        }
    }
}

fn wait_event(conn: &RustConnection, deadline: Instant) -> Result<Event> {
    loop {
        if let Some(e) = conn.poll_for_event()? {
            return Ok(e);
        }
        if Instant::now() > deadline {
            return Err(anyhow!("timed out waiting for the clipboard owner"));
        }
        {
            use std::os::fd::AsRawFd;
            crate::util::poll_readable(conn.stream().as_raw_fd(), 50);
        }
    }
}
