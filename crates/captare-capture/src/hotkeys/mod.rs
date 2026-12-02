//! Global hotkeys.
//!
//! * Wayland: `org.freedesktop.portal.GlobalShortcuts` (KDE, GNOME 48+, Hyprland portal).
//!   The compositor owns the final key assignment; our accelerators are only preferences.
//!   wlroots compositors, niri and COSMIC have no such portal: [`snippets`] writes the
//!   lines to bind `captare <action>` in their own config instead.
//! * X11: `XGrabKey` on the root window from a dedicated thread (every window manager).
//! * Windows / macOS: the `global-hotkey` crate (RegisterHotKey / Carbon).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use anyhow::{bail, Result};
use captare_core::config::HotkeyBackend;

pub mod accel;
pub mod snippets;
pub use accel::Accelerator;

#[cfg(target_os = "linux")]
mod portal;
#[cfg(target_os = "linux")]
mod x11;
#[cfg(any(windows, target_os = "macos"))]
mod native;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Binding {
    /// Action id passed back to the trigger callback.
    pub id: String,
    /// Human-readable description shown by the desktop's shortcut settings.
    pub label: String,
    /// Preferred accelerator, e.g. `"Ctrl+Shift+4"`. Empty = unassigned (portal lets the
    /// user assign one in system settings).
    pub accelerator: String,
}

pub(crate) type Callback = Arc<dyn Fn(String) + Send + Sync>;

/// The last xdg-activation token handed to Captare (a GlobalShortcuts portal activation,
/// or `XDG_ACTIVATION_TOKEN` of a `captare <action>` launched by the desktop), with when.
static ACTIVATION_TOKEN: std::sync::Mutex<Option<(String, std::time::Instant)>> = std::sync::Mutex::new(None);

/// Remember an activation token so the window the action opens can take the keyboard
/// focus (Mutter refuses focus to windows of a background app without one).
pub fn set_activation_token(token: String) {
    if let Ok(mut t) = ACTIVATION_TOKEN.lock()
        && !token.is_empty()
    {
        *t = Some((token, std::time::Instant::now()));
    }
}

/// Take the activation token, if one arrived in the last 10 s (tokens are single-use).
pub fn take_activation_token() -> Option<String> {
    let (token, at) = ACTIVATION_TOKEN.lock().ok()?.take()?;
    (at.elapsed() < std::time::Duration::from_secs(10)).then_some(token)
}

enum Imp {
    #[cfg(target_os = "linux")]
    Portal(portal::PortalHotkeys),
    #[cfg(target_os = "linux")]
    X11(x11::X11Hotkeys),
    #[cfg(any(windows, target_os = "macos"))]
    Native(native::NativeHotkeys),
    None,
}

pub struct HotkeyManager {
    imp: Imp,
    enabled: Arc<AtomicBool>,
}

impl HotkeyManager {
    pub fn start(
        backend: HotkeyBackend,
        bindings: Vec<Binding>,
        on_trigger: impl Fn(String) + Send + Sync + 'static,
    ) -> Result<HotkeyManager> {
        let enabled = Arc::new(AtomicBool::new(true));
        let flag = enabled.clone();
        let cb: Callback = Arc::new(move |id| {
            if flag.load(Ordering::Relaxed) {
                on_trigger(id)
            }
        });
        let imp = match backend {
            HotkeyBackend::None => Imp::None,
            #[cfg(target_os = "linux")]
            HotkeyBackend::Portal => Imp::Portal(start_portal(bindings, cb)?),
            #[cfg(target_os = "linux")]
            HotkeyBackend::X11 => Imp::X11(x11::X11Hotkeys::start(bindings, cb)?),
            #[cfg(target_os = "linux")]
            HotkeyBackend::Auto => match crate::session_kind() {
                crate::SessionKind::Wayland => Imp::Portal(start_portal(bindings, cb)?),
                _ => Imp::X11(x11::X11Hotkeys::start(bindings, cb)?),
            },
            #[cfg(any(windows, target_os = "macos"))]
            HotkeyBackend::Auto => Imp::Native(native::NativeHotkeys::start(bindings, cb)?),
            #[cfg(any(windows, target_os = "macos"))]
            other => bail!("hotkey backend {other:?} is not available on this platform"),
        };
        Ok(HotkeyManager { imp, enabled })
    }

    /// Replace all bindings.
    pub fn rebind(&self, bindings: Vec<Binding>) -> Result<()> {
        match &self.imp {
            #[cfg(target_os = "linux")]
            Imp::Portal(p) => p.rebind(bindings),
            #[cfg(target_os = "linux")]
            Imp::X11(x) => x.rebind(bindings),
            #[cfg(any(windows, target_os = "macos"))]
            Imp::Native(n) => n.rebind(bindings),
            Imp::None => {
                let _ = bindings;
                Ok(())
            }
        }
    }

    /// Temporarily ignore triggers (ShareX "Disable hotkeys").
    pub fn set_enabled(&self, enabled: bool) {
        self.enabled.store(enabled, Ordering::Relaxed);
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled.load(Ordering::Relaxed)
    }

    pub fn backend_name(&self) -> &'static str {
        match &self.imp {
            #[cfg(target_os = "linux")]
            Imp::Portal(_) => "portal",
            #[cfg(target_os = "linux")]
            Imp::X11(_) => "x11",
            #[cfg(windows)]
            Imp::Native(_) => "win32",
            #[cfg(target_os = "macos")]
            Imp::Native(_) => "carbon",
            Imp::None => "none",
        }
    }

    /// Ask the desktop to show its shortcut configuration UI (portal v2+). Returns an
    /// error when unsupported.
    pub fn configure(&self) -> Result<()> {
        match &self.imp {
            #[cfg(target_os = "linux")]
            Imp::Portal(p) => p.configure(),
            _ => bail!("shortcut configuration UI not available for this backend"),
        }
    }
}

/// Start the portal backend after checking (with a timeout) that a portal implements
/// GlobalShortcuts, so desktops without one fail at once with a clear message instead
/// of waiting on the portal.
#[cfg(target_os = "linux")]
fn start_portal(bindings: Vec<Binding>, cb: Callback) -> Result<portal::PortalHotkeys> {
    if crate::services::portal_version("org.freedesktop.portal.GlobalShortcuts").is_none() {
        return Err(NoShortcutPortal { desktop: crate::services::current().name() }.into());
    }
    portal::PortalHotkeys::start(bindings, cb)
}

/// The desktop has no GlobalShortcuts portal (wlroots compositors, niri, COSMIC, GNOME
/// before 48…): apps can't register global shortcuts there, the desktop's own config has
/// to bind `captare <action>`. The app shows its own (translated) explanation for it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NoShortcutPortal {
    pub desktop: &'static str,
}

impl std::fmt::Display for NoShortcutPortal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} has no GlobalShortcuts portal", self.desktop)
    }
}

impl std::error::Error for NoShortcutPortal {}

/// Shortcuts the X11 backend couldn't grab at the last (re)bind because another
/// program holds them (e.g. the desktop's own Print binding).
pub fn unavailable_keys() -> Vec<String> {
    #[cfg(target_os = "linux")]
    {
        x11::unavailable_keys()
    }
    #[cfg(not(target_os = "linux"))]
    Vec::new()
}

/// Parse bindings, skipping (and logging) invalid accelerators.
pub(crate) fn parse_bindings(bindings: &[Binding]) -> Vec<(Binding, Option<Accelerator>)> {
    bindings
        .iter()
        .map(|b| {
            let acc = if b.accelerator.trim().is_empty() {
                None
            } else {
                match Accelerator::parse(&b.accelerator) {
                    Ok(a) => Some(a),
                    Err(e) => {
                        log::warn!("ignoring hotkey {:?} for {}: {e}", b.accelerator, b.id);
                        None
                    }
                }
            };
            (b.clone(), acc)
        })
        .collect()
}
