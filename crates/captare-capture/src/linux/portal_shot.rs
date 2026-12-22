//! `org.freedesktop.portal.Screenshot` backend (works on every portal-enabled desktop),
//! plus the GNOME Shell screenshot interface which falls back to it, and the checks that
//! tell the user which portal package is missing.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime};

use anyhow::{Context, Result, anyhow, bail};
use ashpd::desktop::screenshot::Screenshot;
use captare_core::Layout;
use image::RgbaImage;

use crate::{Backend, MonitorShot, WindowInfo, WindowShot};

/// Max size of a screenshot file we are willing to decode.
const MAX_FILE: u64 = 512 << 20;
/// How long a portal / D-Bus availability probe may take (once the portal runs: the first
/// contact waits longer, see [`crate::services::wait_for_portal`]).
const PROBE_TIMEOUT: Duration = Duration::from_secs(5);

const PORTAL_DEST: &str = "org.freedesktop.portal.Desktop";
const PORTAL_PATH: &str = "/org/freedesktop/portal/desktop";

pub(crate) struct PortalBackend {
    name: &'static str,
    /// Use org.gnome.Shell.Screenshot before the portal (GNOME only; GNOME 41+ allows it
    /// only for its own tools, so a refusal is remembered and the portal used directly).
    gnome_shell: bool,
    shell_denied: AtomicBool,
}

impl PortalBackend {
    pub fn new() -> Result<PortalBackend> {
        require_screenshot_portal()?;
        Ok(PortalBackend { name: "portal", gnome_shell: false, shell_denied: AtomicBool::new(false) })
    }

    pub fn gnome() -> PortalBackend {
        PortalBackend { name: "gnome", gnome_shell: true, shell_denied: AtomicBool::new(false) }
    }

    /// The whole desktop. `cursor` only reaches GNOME Shell: the portal has no such option.
    fn whole(&self, interactive: bool, cursor: bool) -> Result<RgbaImage> {
        if self.gnome_shell && !interactive && !self.shell_denied.load(Ordering::Relaxed) {
            match gnome_shell_screenshot(cursor) {
                Ok(img) => return Ok(img),
                Err(e) => {
                    log::info!("GNOME Shell screenshot unavailable, using the portal from now on: {e:#}");
                    self.shell_denied.store(true, Ordering::Relaxed);
                }
            }
        }
        require_screenshot_portal()?;
        portal_screenshot(interactive)
    }
}

/// Session bus connection whose method calls time out.
fn bus() -> Result<zbus::blocking::Connection> {
    zbus::blocking::connection::Builder::session()?.method_timeout(PROBE_TIMEOUT).build().context("connecting to the D-Bus session bus")
}

/// The `version` property of a portal interface, or why it is unavailable.
fn portal_version(conn: &zbus::blocking::Connection, iface: &str) -> Result<u32> {
    let reply = conn.call_method(Some(PORTAL_DEST), PORTAL_PATH, Some("org.freedesktop.DBus.Properties"), "Get", &(iface, "version"))?;
    let v: zbus::zvariant::OwnedValue = reply.body().deserialize()?;
    Ok(u32::try_from(v)?)
}

/// Explain a missing portal interface, naming the package to install.
fn missing_portal(iface_short: &str, err: &anyhow::Error) -> anyhow::Error {
    let d = crate::desktop();
    let pkg = crate::desktop::portal_package(d);
    let s = format!("{err:#}");
    if s.contains("ServiceUnknown") || s.contains("was not provided by any .service files") {
        anyhow!("xdg-desktop-portal is not installed or not running; install `xdg-desktop-portal` and `{pkg}` ({})", d.name())
    } else if s.contains("Timeout") || s.contains("timed out") {
        anyhow!("the desktop portal did not answer within {} s; check that `{pkg}` works ({})", PROBE_TIMEOUT.as_secs(), d.name())
    } else {
        anyhow!("no desktop portal backend offers {iface_short} on {}; install `{pkg}` (and make sure it is started for this session)", d.name())
    }
}

fn probe(iface: &'static str, short: &str) -> std::result::Result<u32, (String, bool)> {
    crate::services::wait_for_portal();
    let r = bus().and_then(|c| portal_version(&c, iface));
    match &r {
        Ok(v) => log::debug!("portal {iface}: version {v}"),
        Err(e) => log::debug!("portal {iface}: {e:#}"),
    }
    r.map_err(|e| (missing_portal(short, &e).to_string(), crate::services::is_timeout(&format!("{e:#}"))))
}

/// Fail with a helpful message unless the Screenshot portal is available (cached, except
/// when the portal didn't answer in time).
pub(crate) fn require_screenshot_portal() -> Result<()> {
    static R: std::sync::Mutex<Option<std::result::Result<u32, String>>> = std::sync::Mutex::new(None);
    if let Some(r) = R.lock().ok().and_then(|g| g.clone()) {
        return r.map(|_| ()).map_err(|e| anyhow!("{e}"));
    }
    let r = match probe("org.freedesktop.portal.Screenshot", "screenshots") {
        Ok(v) => Ok(v),
        Err((e, true)) => return Err(anyhow!("{e}")),
        Err((e, false)) => Err(e),
    };
    if let Ok(mut g) = R.lock() {
        *g = Some(r.clone());
    }
    r.map(|_| ()).map_err(|e| anyhow!("{e}"))
}

/// Fail with a helpful message unless the ScreenCast portal is available (not cached: the
/// user may install the backend while Captare runs). Returns the available source types
/// bitmask (1 = monitor, 2 = window, 4 = virtual) when the portal reports it.
pub(crate) fn require_screencast_portal() -> Result<u32> {
    crate::services::wait_for_portal();
    let conn = bus()?;
    let version = portal_version(&conn, "org.freedesktop.portal.ScreenCast").map_err(|e| {
        log::debug!("portal ScreenCast: {e:#}");
        missing_portal("screen recording (ScreenCast)", &e)
    })?;
    let types = conn
        .call_method(Some(PORTAL_DEST), PORTAL_PATH, Some("org.freedesktop.DBus.Properties"), "Get", &("org.freedesktop.portal.ScreenCast", "AvailableSourceTypes"))
        .ok()
        .and_then(|r| r.body().deserialize::<zbus::zvariant::OwnedValue>().ok())
        .and_then(|v| u32::try_from(v).ok())
        .unwrap_or(0b11);
    log::debug!("portal ScreenCast: version {version}, source types {types:#05b} (1 monitor, 2 window, 4 virtual)");
    Ok(types)
}

pub(crate) fn portal_screenshot(interactive: bool) -> Result<RgbaImage> {
    log::debug!("asking the portal for a screenshot (interactive: {interactive})");
    let t = std::time::Instant::now();
    let uri = smol::block_on(async {
        let req = Screenshot::request().interactive(interactive).modal(true).send().await?;
        req.response().map(|r| r.uri().as_str().to_string())
    })
    .map_err(|e| {
        log::debug!("the screenshot portal answered after {} ms: {e}", t.elapsed().as_millis());
        match e {
            ashpd::Error::Response(ashpd::desktop::ResponseError::Cancelled) => anyhow!("capture cancelled"),
            e => anyhow!("screenshot portal: {e}"),
        }
    })?;
    let path = crate::util::path_from_file_uri(&uri).ok_or_else(|| anyhow!("portal returned non-file URI"))?;
    // Remove the portal's copy even when decoding fails, so a private capture is never
    // left behind in the user's Pictures folder.
    let img = load_bounded(&path);
    log::debug!("the portal's screenshot {} ({} ms)", path.display(), t.elapsed().as_millis());
    remove_portal_file(&path);
    img
}

fn load_bounded(path: &Path) -> Result<RgbaImage> {
    let meta = std::fs::metadata(path).with_context(|| format!("reading {}", path.display()))?;
    if meta.len() > MAX_FILE {
        bail!("screenshot file too large");
    }
    let mut reader = image::ImageReader::open(path)?.with_guessed_format()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(32768);
    limits.max_image_height = Some(32768);
    limits.max_alloc = Some(2 << 30);
    reader.limits(limits);
    Ok(reader.decode()?.to_rgba8())
}

/// The portal writes the capture to a file on our behalf; Captare manages saving itself,
/// so remove the portal's copy - but only if it was just created (never touch older files).
fn remove_portal_file(path: &Path) {
    let fresh = std::fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| SystemTime::now().duration_since(t).ok())
        .is_some_and(|age| age < Duration::from_secs(30));
    if !fresh {
        log::debug!("{} is not new: left in place", path.display());
    } else if let Err(e) = std::fs::remove_file(path) {
        log::warn!("the portal's copy of the screenshot stays in {}: {e}", path.display());
    }
}

fn gnome_shell_screenshot(cursor: bool) -> Result<RgbaImage> {
    let conn = zbus::blocking::connection::Builder::session()?.method_timeout(Duration::from_secs(10)).build()?;
    let dir = crate::util::runtime_dir()?;
    let file: PathBuf = dir.join(format!("gnome-shot-{}.png", std::process::id()));
    let reply = conn.call_method(
        Some("org.gnome.Shell.Screenshot"),
        "/org/gnome/Shell/Screenshot",
        Some("org.gnome.Shell.Screenshot"),
        "Screenshot",
        // (include_cursor, flash, filename)
        &(cursor, false, file.to_string_lossy().as_ref()),
    )?;
    let (ok, used): (bool, String) = reply.body().deserialize()?;
    if !ok {
        bail!("GNOME Shell screenshot failed");
    }
    let used = PathBuf::from(used);
    if !used.starts_with(&dir) {
        bail!("GNOME Shell wrote the screenshot somewhere unexpected");
    }
    let img = load_bounded(&used);
    let _ = std::fs::remove_file(&used);
    img
}

impl Backend for PortalBackend {
    fn grabs_cursor_layer(&self) -> bool {
        false
    }
    fn name(&self) -> &'static str {
        self.name
    }

    fn layout(&self) -> Result<Layout> {
        super::session_layout()
    }

    fn capture_monitors(&self, show_cursor: bool) -> Result<Vec<MonitorShot>> {
        let layout = super::session_layout()
            .map_err(|e| log::warn!("no monitor layout: {e:#}"))
            .unwrap_or_default();
        let img = self.whole(false, show_cursor)?;
        Ok(crate::split_workspace_image(&img, &layout))
    }

    fn capture_active_window(&self, show_cursor: bool, _decorations: bool) -> Result<WindowShot> {
        super::capture_active_by_crop(self, show_cursor)
    }

    fn capture_window_interactive(&self, _show_cursor: bool, _decorations: bool) -> Result<WindowShot> {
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
