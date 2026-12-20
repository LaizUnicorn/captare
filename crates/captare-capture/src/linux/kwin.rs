//! KDE KWin `org.kde.KWin.ScreenShot2` backend (Plasma 5.22+, Wayland and X11).
//!
//! KWin only answers clients whose executable is listed in a `.desktop` file carrying
//! `X-KDE-DBUS-Restricted-Interfaces=org.kde.KWin.ScreenShot2`. When that is missing
//! KWin replies `org.kde.KWin.ScreenShot2.Error.NoAuthorized`; [`KwinBackend::new`]
//! probes for that and the caller falls back to the portal.
//!
//! Window enumeration and cursor position come from a short-lived KWin script that
//! reports back over D-Bus.

use std::collections::HashMap;
use std::io::Read;
use std::os::fd::{AsFd, OwnedFd};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use captare_core::{Layout, Rect};
use image::RgbaImage;
use serde::Deserialize;
use zbus::blocking::Connection;
use zbus::zvariant::{Fd, OwnedValue, Value};

use crate::{Backend, MonitorShot, WindowInfo, WindowShot};

const DEST: &str = "org.kde.KWin";
const PATH: &str = "/org/kde/KWin/ScreenShot2";
const IFACE: &str = "org.kde.KWin.ScreenShot2";
/// Upper bound for a single captured image (8K × 8K × 4 bytes).
const MAX_IMAGE_BYTES: usize = 8192 * 8192 * 4;
const CALL_TIMEOUT: Duration = Duration::from_secs(10);
/// For KWin's own window picker, which answers once the user has picked.
const PICK_TIMEOUT: Duration = Duration::from_secs(60);

pub(crate) struct KwinBackend {
    conn: Connection,
    /// Include window shadows in window captures (`capture.window_shadow`).
    shadow: std::sync::atomic::AtomicBool,
}

/// Error raised when KWin refuses access, so callers can fall back.
#[derive(Debug)]
pub(crate) struct NotAuthorized(pub String);
impl std::fmt::Display for NotAuthorized {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "KWin refused screenshot access ({}). Install the Captare .desktop file with X-KDE-DBUS-Restricted-Interfaces=org.kde.KWin.ScreenShot2 and an Exec= pointing at this binary.",
            self.0
        )
    }
}
impl std::error::Error for NotAuthorized {}

impl KwinBackend {
    pub fn new() -> Result<KwinBackend> {
        let conn = session_bus(CALL_TIMEOUT)?;
        let b = KwinBackend { conn, shadow: std::sync::atomic::AtomicBool::new(false) };
        // Probe: a 1×1 area capture is cheap and tells us whether we are authorized.
        b.call_capture("CaptureArea", &(0i32, 0i32, 1u32, 1u32), false, false, false)?;
        Ok(b)
    }

    /// Capture options. KWin leaves the caller's own windows out unless told otherwise;
    /// Captare's windows are included (as in ShareX: pinned images, the QR code window,
    /// its own settings) except where `hide_own` asks for the live screen without them.
    fn options(&self, cursor: bool, decorations: bool, hide_own: bool) -> HashMap<&'static str, Value<'static>> {
        let mut o = HashMap::new();
        o.insert("include-cursor", Value::from(cursor));
        o.insert("include-decoration", Value::from(decorations));
        // Shadows only matter for window captures (decorations are on for those).
        o.insert("include-shadow", Value::from(decorations && self.shadow.load(std::sync::atomic::Ordering::Relaxed)));
        o.insert("native-resolution", Value::from(true));
        o.insert("hide-caller-windows", Value::from(hide_own));
        o
    }

    /// Call a capture method. `args` are the method-specific leading arguments; options and
    /// the pipe fd are appended.
    fn call_capture<A>(&self, method: &str, args: &A, cursor: bool, decorations: bool, hide_own: bool) -> Result<(RgbaImage, HashMap<String, OwnedValue>)>
    where
        A: CaptureArgs,
    {
        self.call_capture_on(&self.conn, method, args, cursor, decorations, hide_own)
    }

    fn call_capture_on<A>(&self, conn: &Connection, method: &str, args: &A, cursor: bool, decorations: bool, hide_own: bool) -> Result<(RgbaImage, HashMap<String, OwnedValue>)>
    where
        A: CaptureArgs,
    {
        let t = std::time::Instant::now();
        let (read_fd, write_fd) = pipe()?;
        // Read concurrently: KWin may write before or after replying.
        let reader = std::thread::spawn(move || -> std::io::Result<Vec<u8>> {
            let mut f = std::fs::File::from(read_fd);
            let mut buf = Vec::new();
            (&mut f).take(MAX_IMAGE_BYTES as u64 + 1).read_to_end(&mut buf)?;
            Ok(buf)
        });
        let opts = self.options(cursor, decorations, hide_own);
        let reply = args.call(conn, method, opts, Fd::from(write_fd.as_fd()));
        drop(write_fd);
        let reply = match reply {
            Ok(m) => m,
            Err(e) => {
                // The reader ends by itself once KWin closes its end of the pipe. Waiting for
                // that here could take forever after a timeout.
                drop(reader);
                let s = e.to_string();
                log::debug!("KWin {method} failed after {} ms: {s}", t.elapsed().as_millis());
                if s.contains("NoAuthorized") || s.contains("AccessDenied") {
                    return Err(NotAuthorized(s).into());
                }
                if s.contains("Cancelled") {
                    bail!("capture cancelled");
                }
                return Err(anyhow!("KWin {method}: {s}"));
            }
        };
        let meta: HashMap<String, OwnedValue> = reply.body().deserialize().context("KWin reply")?;
        let data = reader.join().map_err(|_| anyhow!("reader panicked"))??;
        if data.len() > MAX_IMAGE_BYTES {
            bail!("KWin image exceeds size limit");
        }
        let img = decode(&meta, &data)?;
        log::debug!(
            "KWin {method}: {}x{}, QImage format {}, {} bytes ({} ms)",
            img.width(),
            img.height(),
            meta_u32(&meta, "format").unwrap_or(0),
            data.len(),
            t.elapsed().as_millis()
        );
        Ok((img, meta))
    }

    fn capture_screen(&self, name: &str, cursor: bool, hide_own: bool) -> Result<RgbaImage> {
        Ok(self.call_capture("CaptureScreen", &(name.to_string(),), cursor, false, hide_own)?.0)
    }

    fn capture_all(&self, show_cursor: bool, hide_own: bool) -> Result<Vec<MonitorShot>> {
        let layout = self.layout_impl()?;
        // One screen KWin can't capture (it times out per call) doesn't fail the others.
        let results = layout.monitors.into_iter().map(|m| {
            let r = self.capture_screen(&m.name, show_cursor, hide_own);
            (m, r)
        });
        crate::tolerate_failed_outputs(results.collect())
    }

    fn layout_impl(&self) -> Result<Layout> {
        match crate::session_kind() {
            crate::SessionKind::Wayland => super::wayland::layout(),
            _ => super::x11::layout(),
        }
    }

}

/// Session bus connection whose method calls time out (a capture of a large desktop
/// takes well under a second; a stuck KWin must not hang Captare).
fn session_bus(timeout: Duration) -> Result<Connection> {
    zbus::blocking::connection::Builder::session()?.method_timeout(timeout).build().context("D-Bus session bus")
}

impl Backend for KwinBackend {
    fn set_window_shadow(&self, on: bool) {
        self.shadow.store(on, std::sync::atomic::Ordering::Relaxed);
    }

    fn name(&self) -> &'static str {
        "kwin"
    }

    fn layout(&self) -> Result<Layout> {
        self.layout_impl()
    }

    fn capture_monitors(&self, show_cursor: bool) -> Result<Vec<MonitorShot>> {
        self.capture_all(show_cursor, false)
    }

    fn capture_monitors_without_own(&self, show_cursor: bool) -> Result<Vec<MonitorShot>> {
        self.capture_all(show_cursor, true)
    }

    fn capture_monitor(&self, index: usize, show_cursor: bool) -> Result<MonitorShot> {
        let layout = self.layout_impl()?;
        let n = layout.monitors.len();
        let monitor = layout.monitors.into_iter().nth(index).ok_or_else(|| crate::monitor_not_found(index, n))?;
        Ok(MonitorShot { image: self.capture_screen(&monitor.name, show_cursor, false)?, monitor })
    }

    fn capture_active_window(&self, show_cursor: bool, decorations: bool) -> Result<WindowShot> {
        let info = super::active_window()
            .map_err(|e| log::warn!("the active window's name is unknown: {e:#}"))
            .ok()
            .flatten();
        let (image, meta) = self.call_capture("CaptureActiveWindow", &(), show_cursor, decorations, false)?;
        Ok(WindowShot { info, scale: meta_scale(&meta, &image), image })
    }

    fn capture_window_interactive(&self, show_cursor: bool, decorations: bool) -> Result<WindowShot> {
        // kind 0 = window, 1 = screen
        let conn = session_bus(PICK_TIMEOUT)?;
        let (image, meta) = self.call_capture_on(&conn, "CaptureInteractive", &(0u32,), show_cursor, decorations, false)?;
        Ok(WindowShot { info: None, scale: meta_scale(&meta, &image), image })
    }

    // KWin scripts on Wayland; EWMH on X11 (KWin scripts report device pixels there,
    // EWMH gives the same rectangles in Captare's logical space).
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

fn meta_scale(meta: &HashMap<String, OwnedValue>, _img: &RgbaImage) -> f64 {
    meta.get("scale").and_then(|v| f64::try_from(v).ok()).unwrap_or(1.0)
}

/// Method-specific argument tuples.
trait CaptureArgs {
    fn call(&self, conn: &Connection, method: &str, opts: HashMap<&'static str, Value<'static>>, fd: Fd<'_>) -> zbus::Result<zbus::Message>;
}

impl CaptureArgs for () {
    fn call(&self, c: &Connection, m: &str, o: HashMap<&'static str, Value<'static>>, fd: Fd<'_>) -> zbus::Result<zbus::Message> {
        c.call_method(Some(DEST), PATH, Some(IFACE), m, &(o, fd))
    }
}
impl CaptureArgs for (String,) {
    fn call(&self, c: &Connection, m: &str, o: HashMap<&'static str, Value<'static>>, fd: Fd<'_>) -> zbus::Result<zbus::Message> {
        c.call_method(Some(DEST), PATH, Some(IFACE), m, &(self.0.as_str(), o, fd))
    }
}
impl CaptureArgs for (u32,) {
    fn call(&self, c: &Connection, m: &str, o: HashMap<&'static str, Value<'static>>, fd: Fd<'_>) -> zbus::Result<zbus::Message> {
        c.call_method(Some(DEST), PATH, Some(IFACE), m, &(self.0, o, fd))
    }
}
impl CaptureArgs for (i32, i32, u32, u32) {
    fn call(&self, c: &Connection, m: &str, o: HashMap<&'static str, Value<'static>>, fd: Fd<'_>) -> zbus::Result<zbus::Message> {
        c.call_method(Some(DEST), PATH, Some(IFACE), m, &(self.0, self.1, self.2, self.3, o, fd))
    }
}

pub(crate) fn pipe() -> Result<(OwnedFd, OwnedFd)> {
    let mut fds = [0i32; 2];
    // SAFETY: fds is a valid 2-element array; return value checked.
    if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) } != 0 {
        return Err(std::io::Error::last_os_error()).context("pipe2");
    }
    use std::os::fd::FromRawFd;
    // SAFETY: both fds were just created and are owned by us.
    Ok(unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) })
}

fn meta_u32(meta: &HashMap<String, OwnedValue>, key: &str) -> Result<u32> {
    meta.get(key).and_then(|v| u32::try_from(v).ok().or_else(|| i32::try_from(v).ok().map(|i| i.max(0) as u32))).ok_or_else(|| anyhow!("KWin reply lacks {key}"))
}

fn decode(meta: &HashMap<String, OwnedValue>, data: &[u8]) -> Result<RgbaImage> {
    let w = meta_u32(meta, "width")?;
    let h = meta_u32(meta, "height")?;
    let stride = meta_u32(meta, "stride")? as usize;
    let format = meta_u32(meta, "format")?;
    decode_qimage(data, w, h, stride, format)
}

/// Decode raw QImage pixel data (little-endian host).
pub(crate) fn decode_qimage(data: &[u8], w: u32, h: u32, stride: usize, format: u32) -> Result<RgbaImage> {
    if w == 0 || h == 0 || w > 32768 || h > 32768 {
        bail!("implausible image size {w}x{h}");
    }
    let img = match format {
        // Format_RGB32 (0xffRRGGBB), Format_ARGB32, Format_ARGB32_Premultiplied
        4 => crate::util::bgra_to_rgba(data, w, h, stride, false, false),
        5 => crate::util::bgra_to_rgba(data, w, h, stride, false, true),
        6 => crate::util::bgra_to_rgba(data, w, h, stride, true, true),
        // Format_RGBX8888, Format_RGBA8888, Format_RGBA8888_Premultiplied
        16..=18 => {
            let row = w as usize * 4;
            let need = stride.checked_mul(h as usize - 1).and_then(|n| n.checked_add(row));
            if stride < row || need.is_none_or(|n| data.len() < n) {
                None
            } else {
                let mut out = Vec::with_capacity(row * h as usize);
                for y in 0..h as usize {
                    for px in data[y * stride..y * stride + row].as_chunks::<4>().0 {
                        let a = if format == 16 { 255 } else { px[3] };
                        if format == 18 && a != 0 && a != 255 {
                            let un = |c: u8| ((c as u32 * 255 + a as u32 / 2) / a as u32).min(255) as u8;
                            out.extend_from_slice(&[un(px[0]), un(px[1]), un(px[2]), a]);
                        } else {
                            out.extend_from_slice(&[px[0], px[1], px[2], a]);
                        }
                    }
                }
                RgbaImage::from_raw(w, h, out)
            }
        }
        other => bail!("unsupported QImage format {other}"),
    };
    img.ok_or_else(|| anyhow!("KWin image data truncated"))
}

// ---- KWin script for window list and cursor position

#[derive(Debug, Default)]
pub(crate) struct ScriptReport {
    pub windows: Vec<WindowInfo>,
    pub cursor: Option<(i32, i32)>,
}

#[derive(Deserialize)]
struct RawReport {
    windows: Vec<RawWindow>,
    cursor: Option<[f64; 2]>,
}

#[derive(Deserialize)]
struct RawWindow {
    id: String,
    title: String,
    app: String,
    pid: Option<i64>,
    x: f64,
    y: f64,
    w: f64,
    h: f64,
    active: bool,
    /// Without the title bar and borders KWin draws: `[x, y, w, h]`.
    inner: Option<[f64; 4]>,
}

/// Edge by edge: with a fractional scale a window sits between whole units, and a rounded
/// width on top of a rounded left edge would miss the right one.
fn rounded([x, y, w, h]: [f64; 4]) -> Rect {
    let (l, t) = (x.round() as i32, y.round() as i32);
    Rect::new(l, t, (x + w).round() as i32 - l, (y + h).round() as i32 - t)
}

/// KWin's windows, topmost first, each preceded by its content (`part`) where that differs, so
/// the overlay snaps to the content first and to the whole window over the title bar, as on
/// Windows. Content hidden whole by a window above it is left out.
fn targets(raw: Vec<RawWindow>) -> Vec<WindowInfo> {
    let mut out: Vec<WindowInfo> = Vec::with_capacity(raw.len() * 2);
    for w in raw {
        let logical = rounded([w.x, w.y, w.w, w.h]);
        if logical.is_empty() {
            continue;
        }
        let info = WindowInfo { id: w.id, title: w.title, app_id: w.app, logical, pid: w.pid.and_then(|p| u32::try_from(p).ok()), active: w.active, part: false };
        if let Some(c) = w.inner.and_then(|c| rounded(c).intersect(&logical))
            && crate::util::is_content_area(c, logical)
            && !out.iter().any(|o| !o.part && o.logical.intersect(&c) == Some(c))
        {
            out.push(WindowInfo { logical: c, part: true, ..info.clone() });
        }
        out.push(info);
    }
    out
}

struct Receiver {
    tx: std::sync::Mutex<Option<mpsc::Sender<String>>>,
}

#[zbus::interface(name = "io.github.captare.Capture")]
impl Receiver {
    fn report(&self, json: String) {
        if json.len() > 4 << 20 {
            log::warn!("the window list from the KWin script is too large ({} bytes)", json.len());
            return;
        }
        if let Some(tx) = self.tx.lock().ok().and_then(|mut g| g.take()) {
            let _ = tx.send(json);
        }
    }
}

/// (`seen`: the window of a floating Plasma panel is thicker than the panel, see-through and over
/// the windows beside it. The panel itself is as thick as the room maximized windows leave it. It
/// touches the screen's edge while a window is at it, and otherwise floats in the middle of its
/// own window; the gap to the edge then belongs to it.)
const SCRIPT: &str = r#"
(function () {
  function seen(w, list) {
    var g = w.frameGeometry, f = { x: g.x, y: g.y, width: g.width, height: g.height };
    try {
      var s = workspace.clientArea(KWin.ScreenArea, w), a = workspace.clientArea(KWin.MaximizeArea, w);
      var tall = g.height > g.width, thick = tall ? g.width : g.height;
      var from = tall ? g.x : g.y, to = from + thick;
      var low = tall ? s.x : s.y, high = low + (tall ? s.width : s.height);
      var free = tall ? a.x : a.y, end = free + (tall ? a.width : a.height);
      var first = Math.abs(from - low) < 1.5, last = Math.abs(to - high) < 1.5;
      if (first === last) return f;
      var room = first ? free - low : high - end;
      if (!(room >= 8 && room < thick)) return f;
      var floats = true;
      for (var i = 0; i < list.length; i++) {
        var o = list[i], b = o.frameGeometry;
        if (o === w || o.minimized || o.deleted === true || o.hidden === true || !(o.normalWindow || o.dialog || o.utility)) continue;
        if (!o.onAllDesktops && o.desktops && desk && o.desktops.indexOf(desk) < 0) continue;
        if (b.x < g.x + g.width && b.x + b.width > g.x && b.y < g.y + g.height && b.y + b.height > g.y) floats = false;
      }
      var t = floats ? room + (thick - room) / 2 : room;
      if (tall) { if (last) f.x = to - t; f.width = t; } else { if (last) f.y = to - t; f.height = t; }
    } catch (e) {}
    return f;
  }
  var out = [];
  var list = workspace.stackingOrder;
  var active = workspace.activeWindow;
  var desk = workspace.currentDesktop;
  for (var i = list.length - 1; i >= 0; i--) {
    var w = list[i];
    if (!(w.normalWindow || w.dialog || w.utility || w.dock || w.splash || w.popupWindow || w.popupMenu || w.dropdownMenu || w.comboBox ||
      w.notification || w.criticalNotification || w.appletPopup)) continue;
    if (w.minimized || w.deleted === true || w.hidden === true || w.opacity === 0) continue;
    if (w.activities && w.activities.length && workspace.currentActivity && w.activities.indexOf(workspace.currentActivity) < 0) continue;
    if (!w.onAllDesktops && w.desktops && desk && w.desktops.indexOf(desk) < 0) continue;
    var g = w.dock ? seen(w, list) : w.frameGeometry, c = w.clientGeometry;
    out.push({ id: String(w.internalId), title: String(w.caption || ""),
      app: String(w.resourceClass || w.desktopFileName || ""), pid: w.pid || null,
      x: g.x, y: g.y, w: g.width, h: g.height, active: w === active,
      inner: w.dock || !c ? null : [c.x, c.y, c.width, c.height] });
  }
  var p = workspace.cursorPos;
  callDBus("@SERVICE@", "@PATH@", "io.github.captare.Capture", "Report",
    JSON.stringify({ windows: out, cursor: p ? [p.x, p.y] : null }));
})();
"#;

/// Window list + cursor via a KWin script (works without ScreenShot2 authorization).
pub(crate) fn script_report() -> Result<ScriptReport> {
    let conn = session_bus(CALL_TIMEOUT)?;
    run_kwin_script(&conn)
}

/// Leaves this process's windows of the sizes in `@WANT@` out of every recording of the screen
/// (KWin 6.6 and later), and answers whether KWin can do that and how many it did.
const HIDE_SCRIPT: &str = r#"
(function () {
  var want = @WANT@, can = false, hidden = 0;
  var list = workspace.stackingOrder;
  for (var i = 0; i < list.length; i++) {
    var w = list[i], g = w.frameGeometry;
    if (typeof w.excludeFromCapture !== "boolean") continue;
    can = true;
    if (w.pid !== @PID@ || w.deleted === true) continue;
    for (var n = 0; n < want.length; n++) {
      if (Math.abs(g.width - want[n][0]) >= 2 || Math.abs(g.height - want[n][1]) >= 2) continue;
      w.excludeFromCapture = true;
      if (w.excludeFromCapture === true) hidden++;
      want.splice(n, 1);
      break;
    }
  }
  callDBus("@SERVICE@", "@PATH@", "io.github.captare.Capture", "Report", JSON.stringify({ can: can, hidden: hidden }));
})();
"#;

#[derive(Deserialize)]
struct HideReport {
    can: bool,
    hidden: usize,
}

fn hide_windows(sizes: &[(i32, i32)]) -> Result<HideReport> {
    let want: Vec<[i32; 2]> = sizes.iter().map(|s| [s.0, s.1]).collect();
    let script = HIDE_SCRIPT.replace("@WANT@", &serde_json::to_string(&want)?).replace("@PID@", &std::process::id().to_string());
    serde_json::from_str(&run_script(&session_bus(CALL_TIMEOUT)?, &script)?).context("parsing KWin's answer")
}

/// Whether KWin can leave windows out of recordings of the screen.
pub(crate) fn can_hide_windows() -> Result<bool> {
    Ok(hide_windows(&[])?.can)
}

/// Leave this process's windows of these (logical) sizes out of recordings of the screen.
/// Windows just opened may not be on the screen yet: asked again for a moment.
pub(crate) fn hide_from_capture(sizes: &[(i32, i32)]) -> Result<bool> {
    for _ in 0..10 {
        let r = hide_windows(sizes)?;
        if !r.can {
            return Ok(false);
        }
        if r.hidden == sizes.len() {
            return Ok(true);
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    Ok(false)
}

static SCRIPT_COUNTER: AtomicU32 = AtomicU32::new(0);

fn run_kwin_script(conn: &Connection) -> Result<ScriptReport> {
    let t = std::time::Instant::now();
    let result = run_script(conn, SCRIPT).and_then(|json| {
        let raw: RawReport = serde_json::from_str(&json).context("parsing KWin window list")?;
        Ok(ScriptReport {
            windows: targets(raw.windows),
            // Not rounded: at a monitor's far edge that would be the next one.
            cursor: raw.cursor.map(|c| (c[0].floor() as i32, c[1].floor() as i32)),
        })
    });
    match &result {
        Ok(r) => log::debug!("KWin script: {} window(s), cursor {} ({} ms)", r.windows.len(), if r.cursor.is_some() { "known" } else { "unknown" }, t.elapsed().as_millis()),
        Err(_) => log::debug!("KWin script failed after {} ms", t.elapsed().as_millis()),
    }
    result
}

/// Run `script` once in KWin and return what it reports.
fn run_script(conn: &Connection, script: &str) -> Result<String> {
    let n = SCRIPT_COUNTER.fetch_add(1, Ordering::Relaxed);
    let obj_path = format!("/io/github/captare/Capture{n}");
    let service = conn.unique_name().ok_or_else(|| anyhow!("no unique bus name"))?.to_string();
    let (tx, rx) = mpsc::channel();
    conn.object_server().at(obj_path.as_str(), Receiver { tx: std::sync::Mutex::new(Some(tx)) }).context("registering D-Bus receiver")?;

    let dir = crate::util::runtime_dir()?;
    let script_path = dir.join(format!("kwin-windows-{}-{n}.js", std::process::id()));
    let body = script.replace("@SERVICE@", &service).replace("@PATH@", &obj_path);
    captare_core::fsutil::atomic_write(&script_path, body.as_bytes(), 0o600)?;
    let plugin = format!("captare-windows-{}-{n}", std::process::id());

    let result = (|| -> Result<String> {
        let reply =
            conn.call_method(Some("org.kde.KWin"), "/Scripting", Some("org.kde.kwin.Scripting"), "loadScript", &(script_path.to_string_lossy().as_ref(), plugin.as_str()))?;
        let id: i32 = reply.body().deserialize()?;
        if id < 0 {
            bail!("KWin refused to load script");
        }
        // Plasma 6 uses /Scripting/Script<id>; Plasma 5 used /<id>.
        let run6 = conn.call_method(Some("org.kde.KWin"), format!("/Scripting/Script{id}").as_str(), Some("org.kde.kwin.Script"), "run", &());
        if let Err(e) = &run6 {
            log::debug!("running the KWin script the Plasma 6 way failed ({e}); trying Plasma 5's");
            conn.call_method(Some("org.kde.KWin"), format!("/{id}").as_str(), Some("org.kde.kwin.Script"), "run", &())?;
        }
        rx.recv_timeout(Duration::from_secs(3)).context("KWin script did not report")
    })();

    let _ = conn.call_method(Some("org.kde.KWin"), "/Scripting", Some("org.kde.kwin.Scripting"), "unloadScript", &(plugin.as_str(),));
    let _ = std::fs::remove_file(&script_path);
    let _ = conn.object_server().remove::<Receiver, _>(obj_path.as_str());
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn raw(id: &str, at: [f64; 4], inner: Option<[f64; 4]>) -> RawWindow {
        RawWindow { id: id.into(), title: id.into(), app: "app".into(), pid: Some(7), x: at[0], y: at[1], w: at[2], h: at[3], active: false, inner }
    }

    #[test]
    fn the_content_comes_before_its_window() {
        let list = targets(vec![
            raw("dialog", [300.0, 300.0, 200.0, 100.0], Some([300.0, 300.0, 200.0, 100.0])),
            raw("titled", [100.0, 100.0, 600.0, 430.0], Some([100.0, 130.0, 600.0, 400.0])),
            raw("covered", [110.0, 110.0, 300.0, 200.0], Some([110.0, 140.0, 300.0, 170.0])),
            raw("gone", [0.0, 0.0, 0.0, 0.0], None),
        ]);
        let seen: Vec<_> = list.iter().map(|w| (w.id.as_str(), w.part, w.logical)).collect();
        assert_eq!(
            seen,
            [
                ("dialog", false, Rect::new(300, 300, 200, 100)),
                ("titled", true, Rect::new(100, 130, 600, 400)),
                ("titled", false, Rect::new(100, 100, 600, 430)),
                ("covered", false, Rect::new(110, 110, 300, 200)),
            ]
        );
    }

    #[test]
    fn windows_side_by_side_stay_side_by_side_when_rounded() {
        // 125 %: half a screen each.
        let list = targets(vec![raw("l", [0.0, 0.0, 819.6, 864.0], None), raw("r", [819.6, 0.0, 716.4, 864.0], None)]);
        assert_eq!(list[0].logical.right(), list[1].logical.x);
        assert_eq!(list[1].logical.right(), 1536);
    }

    #[test]
    fn qimage_formats() {
        // RGB32: B G R X
        let img = decode_qimage(&[1, 2, 3, 0], 1, 1, 4, 4).unwrap();
        assert_eq!(img.get_pixel(0, 0).0, [3, 2, 1, 255]);
        // ARGB32 premultiplied, half alpha red
        let img = decode_qimage(&[0, 0, 128, 128], 1, 1, 4, 6).unwrap();
        assert_eq!(img.get_pixel(0, 0).0, [255, 0, 0, 128]);
        // RGBA8888
        let img = decode_qimage(&[9, 8, 7, 6], 1, 1, 4, 17).unwrap();
        assert_eq!(img.get_pixel(0, 0).0, [9, 8, 7, 6]);
        // stride padding
        let img = decode_qimage(&[1, 1, 1, 1, 0, 0, 0, 0, 2, 2, 2, 2], 1, 2, 8, 5).unwrap();
        assert_eq!(img.get_pixel(0, 1).0, [2, 2, 2, 2]);
        assert!(decode_qimage(&[0; 3], 1, 1, 4, 5).is_err());
        assert!(decode_qimage(&[0; 4], 1, 1, 4, 99).is_err());
    }
}
