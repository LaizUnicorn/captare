//! Global hotkeys.
//!
//! * KDE Plasma (X11 and Wayland): Plasma's own shortcut service, `org.kde.kglobalaccel`
//!   ([`kglobalaccel`]): the shortcuts show in System Settings → Shortcuts, and a key
//!   changed on either side shows on the other. Falls back to the portal / X11 below.
//! * Wayland: `org.freedesktop.portal.GlobalShortcuts` (GNOME 48+, Hyprland portal).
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
mod kglobalaccel;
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

/// Tells when a shortcut thread, which holds the other half, has ended and released its keys.
#[cfg(any(windows, target_os = "linux"))]
struct Ended(std::sync::Mutex<std::sync::mpsc::Receiver<()>>);

#[cfg(any(windows, target_os = "linux"))]
impl Ended {
    /// The half for the thread, to be dropped as the last thing it does, and the other one.
    fn new() -> (std::sync::mpsc::Sender<()>, Ended) {
        let (running, ended) = std::sync::mpsc::channel();
        (running, Ended(std::sync::Mutex::new(ended)))
    }

    /// Wait for that: milliseconds, and never long, as the UI thread may be the one waiting.
    fn wait(&self) {
        let ended = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if ended.recv_timeout(std::time::Duration::from_secs(1)) == Err(std::sync::mpsc::RecvTimeoutError::Timeout) {
            log::warn!("the shortcut thread takes long to release its keys");
        }
    }
}

/// A shortcut key changed in the desktop's own settings (KDE System Settings), to be
/// written to Captare's settings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyChange {
    /// The binding id (workflow name).
    pub id: String,
    /// The new key in Captare's spelling (`"Ctrl+Shift+4"`); `None` = no key.
    pub accelerator: Option<String>,
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) type ChangeCallback = Arc<dyn Fn(Vec<KeyChange>) + Send + Sync>;

/// The keys the desktop actually assigned through the GlobalShortcuts portal, by binding
/// id, as it describes them (`"Meta+Print"`; empty = no key). The portal only takes our
/// keys as suggestions the first time: later changes are made in the desktop's settings.
static ASSIGNED: std::sync::Mutex<Vec<(String, String)>> = std::sync::Mutex::new(Vec::new());

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) fn set_assigned(keys: Vec<(String, String)>) {
    if let Ok(mut a) = ASSIGNED.lock() {
        *a = keys;
    }
}

/// A shortcut whose key the desktop kept different from the one Captare asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeptKey {
    pub id: String,
    /// The key in Captare's settings.
    pub wanted: String,
    /// The key the desktop uses; empty when it assigned none.
    pub assigned: String,
}

/// The `bindings` whose key the desktop kept different (portal and KDE backends). A
/// description that can't be parsed (a translated key name, say) is never reported.
pub fn kept_keys(bindings: &[Binding]) -> Vec<KeptKey> {
    let assigned = ASSIGNED.lock().map(|a| a.clone()).unwrap_or_default();
    kept_keys_in(bindings, &assigned)
}

fn kept_keys_in(bindings: &[Binding], assigned: &[(String, String)]) -> Vec<KeptKey> {
    bindings
        .iter()
        .filter_map(|b| {
            let wanted = Accelerator::parse(&b.accelerator).ok()?;
            let (_, desc) = assigned.iter().find(|(id, _)| *id == b.id)?;
            let differs = match desc.trim() {
                "" => true,
                d => Accelerator::parse(d).ok()? != wanted,
            };
            differs.then(|| KeptKey { id: b.id.clone(), wanted: b.accelerator.clone(), assigned: desc.trim().to_string() })
        })
        .collect()
}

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
    KGlobalAccel(kglobalaccel::KGlobalAccelHotkeys),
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
        Self::start_with_changes(backend, bindings, on_trigger, |_| {})
    }

    /// [`start`](Self::start), plus `on_change` for keys changed in the desktop's own
    /// shortcut settings (KDE Plasma), so Captare's settings can follow. Called from a
    /// background thread, possibly before this returns (keys changed while Captare was
    /// not running).
    pub fn start_with_changes(
        backend: HotkeyBackend,
        bindings: Vec<Binding>,
        on_trigger: impl Fn(String) + Send + Sync + 'static,
        on_change: impl Fn(Vec<KeyChange>) + Send + Sync + 'static,
    ) -> Result<HotkeyManager> {
        #[cfg_attr(not(target_os = "linux"), allow(unused_variables))]
        let on_change: ChangeCallback = Arc::new(on_change);
        let enabled = Arc::new(AtomicBool::new(true));
        let flag = enabled.clone();
        let cb: Callback = Arc::new(move |id| {
            if flag.load(Ordering::Relaxed) {
                log::debug!("hotkey for {id} pressed");
                on_trigger(id)
            } else {
                log::debug!("hotkey for {id} pressed, but hotkeys are switched off");
            }
        });
        let (count, with_key) = (bindings.len(), bindings.iter().filter(|b| !b.accelerator.trim().is_empty()).count());
        log::debug!("starting hotkeys ({backend:?}, {:?} session): {count} action(s), {with_key} with a key", crate::session_kind());
        let imp = match backend {
            HotkeyBackend::None => Imp::None,
            #[cfg(target_os = "linux")]
            HotkeyBackend::Portal => Imp::Portal(start_portal(bindings, cb)?),
            #[cfg(target_os = "linux")]
            HotkeyBackend::X11 => Imp::X11(x11::X11Hotkeys::start(bindings, cb)?),
            #[cfg(target_os = "linux")]
            HotkeyBackend::Auto => match start_kglobalaccel(&bindings, &cb, on_change) {
                Some(k) => Imp::KGlobalAccel(k),
                None => match crate::session_kind() {
                    crate::SessionKind::Wayland => Imp::Portal(start_portal(bindings, cb)?),
                    _ => Imp::X11(x11::X11Hotkeys::start(bindings, cb)?),
                },
            },
            #[cfg(any(windows, target_os = "macos"))]
            HotkeyBackend::Auto => Imp::Native(native::NativeHotkeys::start(bindings, cb)?),
            #[cfg(any(windows, target_os = "macos"))]
            other => bail!("hotkey backend {other:?} is not available on this platform"),
        };
        let m = HotkeyManager { imp, enabled };
        log::info!("hotkeys started ({})", m.backend_name());
        Ok(m)
    }

    /// Replace all bindings.
    pub fn rebind(&self, bindings: Vec<Binding>) -> Result<()> {
        log::debug!("registering the hotkeys again ({}): {} action(s)", self.backend_name(), bindings.len());
        match &self.imp {
            #[cfg(target_os = "linux")]
            Imp::KGlobalAccel(k) => k.rebind(bindings),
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

    /// Whether the desktop's side is gone, so that [`rebind`](Self::rebind) can only fail and the
    /// shortcuts have to be registered afresh.
    pub fn has_ended(&self) -> bool {
        #[cfg(target_os = "linux")]
        if let Imp::Portal(p) = &self.imp {
            return p.has_ended();
        }
        false
    }

    /// Temporarily ignore triggers (ShareX "Disable hotkeys").
    pub fn set_enabled(&self, enabled: bool) {
        if self.enabled.swap(enabled, Ordering::Relaxed) != enabled {
            log::info!("hotkeys switched {}", if enabled { "on" } else { "off" });
        }
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled.load(Ordering::Relaxed)
    }

    pub fn backend_name(&self) -> &'static str {
        match &self.imp {
            #[cfg(target_os = "linux")]
            Imp::KGlobalAccel(_) => "kglobalaccel",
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

    /// Whether the desktop keeps the shortcuts and Captare follows changes made there
    /// (KDE Plasma's kglobalaccel): keys are applied at once, and the desktop's settings
    /// can change them too.
    pub fn synced_with_desktop(&self) -> bool {
        #[cfg(target_os = "linux")]
        if let Imp::KGlobalAccel(_) = &self.imp {
            return true;
        }
        false
    }

    /// Ask the desktop to show its shortcut configuration UI (portal v2+, KDE System
    /// Settings). Returns an error when unsupported.
    pub fn configure(&self) -> Result<()> {
        match &self.imp {
            #[cfg(target_os = "linux")]
            Imp::KGlobalAccel(k) => k.configure(),
            #[cfg(target_os = "linux")]
            Imp::Portal(p) => p.configure(),
            _ => bail!("shortcut configuration UI not available for this backend"),
        }
    }
}

/// On KDE Plasma, register with Plasma's own shortcut service so the shortcuts live in
/// System Settings and stay in step both ways. `None` elsewhere, in a Flatpak (no access
/// to the service), or when it fails (the caller falls back to the portal / X11).
#[cfg(target_os = "linux")]
fn start_kglobalaccel(bindings: &[Binding], cb: &Callback, on_change: ChangeCallback) -> Option<kglobalaccel::KGlobalAccelHotkeys> {
    if crate::services::current() != crate::Desktop::Kde || crate::portal::sandboxed() {
        return None;
    }
    if !crate::services::name_available(kglobalaccel::SERVICE) {
        log::info!("KDE Plasma without {}: using the portal / X11 shortcuts", kglobalaccel::SERVICE);
        return None;
    }
    match kglobalaccel::KGlobalAccelHotkeys::start(bindings.to_vec(), cb.clone(), on_change) {
        Ok(k) => Some(k),
        Err(e) => {
            log::warn!("KDE global shortcuts unavailable ({e:#}); using the portal / X11 shortcuts");
            None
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

/// Shortcuts the X11 backend (or the Windows / macOS one) couldn't grab at the last
/// (re)bind because another program holds them (e.g. the desktop's own Print binding,
/// or ShareX running beside Captare).
pub fn unavailable_keys() -> Vec<String> {
    #[cfg(target_os = "linux")]
    {
        x11::unavailable_keys()
    }
    #[cfg(any(windows, target_os = "macos"))]
    {
        native::UNAVAILABLE.lock().map(|u| u.clone()).unwrap_or_default()
    }
    #[cfg(not(any(target_os = "linux", windows, target_os = "macos")))]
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

#[cfg(test)]
mod tests {
    use super::*;

    fn b(id: &str, key: &str) -> Binding {
        Binding { id: id.into(), label: id.into(), accelerator: key.into() }
    }

    #[cfg(any(windows, target_os = "linux"))]
    #[test]
    fn dropped_shortcuts_are_waited_for() {
        let (running, ended) = Ended::new();
        let released = Arc::new(AtomicBool::new(false));
        let r = released.clone();
        std::thread::spawn(move || {
            let _running = running;
            std::thread::sleep(std::time::Duration::from_millis(30));
            r.store(true, Ordering::SeqCst);
        });
        ended.wait();
        assert!(released.load(Ordering::SeqCst));
    }

    #[test]
    fn reports_only_keys_the_desktop_kept_different() {
        let bindings = [b("Region", "Ctrl+Print"), b("Full", "Print"), b("Ocr", "Meta+Shift+T"), b("Gif", "Ctrl+Shift+Print"), b("New", "Alt+X")];
        let assigned = [
            // Same key, other spelling: not reported.
            ("Region".to_string(), "Ctrl+Print".to_string()),
            ("Ocr".to_string(), "Shift+Meta+T".to_string()),
            // The desktop kept an older key.
            ("Full".to_string(), "Meta+Print".to_string()),
            // No key assigned (taken by something else).
            ("Gif".to_string(), String::new()),
            // A translated description can't be compared: never reported.
            ("New".to_string(), "Strg+Druck".to_string()),
        ];
        assert_eq!(
            kept_keys_in(&bindings, &assigned),
            vec![
                KeptKey { id: "Full".into(), wanted: "Print".into(), assigned: "Meta+Print".into() },
                KeptKey { id: "Gif".into(), wanted: "Ctrl+Shift+Print".into(), assigned: String::new() },
            ]
        );
    }

    #[test]
    fn nothing_reported_before_the_desktop_answers() {
        assert!(kept_keys_in(&[b("Region", "Ctrl+Print")], &[]).is_empty());
    }
}
