//! Desktop notifications with actions.
//!
//! Linux: `org.freedesktop.Notifications` over D-Bus (KDE, GNOME, dunst, mako, swaync…),
//! with the action listener on a background thread. Action buttons and body markup are
//! used only when the server advertises them; without a server, [`show`] fails fast
//! with [`NoServer`] (logged once). Windows/macOS: `notify-rust`.

use std::path::PathBuf;

use anyhow::Result;

#[derive(Debug, Clone, Default)]
pub struct Notification {
    pub summary: String,
    pub body: String,
    /// Image shown in the notification (e.g. the screenshot thumbnail).
    pub image: Option<PathBuf>,
    /// `(action_key, label)`. The key `"default"` is the click-on-body action.
    pub actions: Vec<(String, String)>,
}

/// Escape text for notification servers that interpret a subset of HTML in the body.
pub fn escape_markup(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            c => out.push(c),
        }
    }
    out
}

/// No notification server answered (none running, or it doesn't respond): callers
/// that must not lose the message (errors) show it another way.
#[derive(Debug, Clone, Copy)]
pub struct NoServer;

impl std::fmt::Display for NoServer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("no notification server is running (org.freedesktop.Notifications)")
    }
}

impl std::error::Error for NoServer {}

/// Whether an error from [`show`] means there is no notification server.
pub fn is_no_server(e: &anyhow::Error) -> bool {
    e.chain().any(|c| c.is::<NoServer>()) || e.downcast_ref::<NoServer>().is_some()
}

/// Whether the notification server shows action buttons (`None`: no server). Probes
/// D-Bus (cached).
pub fn supports_actions() -> Option<bool> {
    #[cfg(target_os = "linux")]
    {
        linux::capabilities().map(|c| c.iter().any(|x| x == "actions"))
    }
    #[cfg(not(target_os = "linux"))]
    Some(true)
}

/// Whether a notification server answered the last probe, without probing (`None`:
/// not probed yet). For UI that renders often.
pub fn cached_available() -> Option<bool> {
    #[cfg(target_os = "linux")]
    {
        linux::cached().map(|c| c.is_some())
    }
    #[cfg(not(target_os = "linux"))]
    Some(true)
}

/// Windows shows notifications only from an app ID it knows; Captare's was never
/// registered, so every notification (captures, uploads, errors) was dropped silently.
/// Registers it for the current user, as a per-user `AppUserModelId` key with the name
/// and icon Windows shows on the notifications (no shortcut or admin rights needed).
/// Cheap and idempotent; call once at start.
#[cfg(windows)]
pub fn register_app_id(icon: Option<&std::path::Path>) -> Result<()> {
    use windows::Win32::System::Registry::{HKEY, HKEY_CURRENT_USER, REG_SZ, RegCloseKey, RegCreateKeyW, RegSetValueExW};
    use windows::core::HSTRING;
    // The installed copy's entry has the same ID: a test copy must not take it over.
    if captare_core::paths::is_test_copy() {
        return Ok(());
    }
    let path = HSTRING::from(format!("Software\\Classes\\AppUserModelId\\{}", captare_core::APP_ID));
    let mut key = HKEY::default();
    // SAFETY: a key under HKCU created/opened for writing and closed below; values are
    // NUL-terminated UTF-16 buffers that outlive the calls.
    unsafe {
        RegCreateKeyW(HKEY_CURRENT_USER, &path, &mut key).ok()?;
        let set = |name: &str, value: &str| {
            let v: Vec<u16> = value.encode_utf16().chain(std::iter::once(0)).collect();
            let bytes = std::slice::from_raw_parts(v.as_ptr() as *const u8, v.len() * 2);
            RegSetValueExW(key, &HSTRING::from(name), None, REG_SZ, Some(bytes)).ok()
        };
        let mut r = set("DisplayName", captare_core::APP_NAME);
        if let (Ok(()), Some(icon)) = (&r, icon) {
            r = set("IconUri", &icon.to_string_lossy());
        }
        let _ = RegCloseKey(key);
        r?;
    }
    log::debug!("notifications: app ID {} registered (icon: {})", captare_core::APP_ID, icon.map(|i| i.display().to_string()).unwrap_or_else(|| "none".into()));
    Ok(())
}

/// Take the entry of [`register_app_id`] away again, for uninstalling.
#[cfg(windows)]
pub fn unregister_app_id() -> Result<()> {
    use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RegDeleteTreeW};
    if captare_core::paths::is_test_copy() {
        return Ok(());
    }
    let path = windows::core::HSTRING::from(format!("Software\\Classes\\AppUserModelId\\{}", captare_core::APP_ID));
    // SAFETY: deletes Captare's own key under HKCU; a missing one is fine.
    let r = unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, &path) };
    if r.0 == 2 { Ok(()) } else { Ok(r.ok()?) }
}

/// Show a notification. `on_action` is called at most once with the invoked action key.
pub fn show(n: Notification, on_action: impl FnOnce(String) + Send + 'static) -> Result<()> {
    #[cfg(target_os = "linux")]
    {
        linux::show(n, on_action)
    }
    #[cfg(any(windows, target_os = "macos"))]
    {
        // Without it macOS may ask which application sends them.
        #[cfg(target_os = "macos")]
        {
            static APP: std::sync::Once = std::sync::Once::new();
            APP.call_once(|| {
                if let Err(e) = notify_rust::set_application(captare_core::APP_ID) {
                    log::warn!("cannot send notifications as Captare: {e}");
                }
            });
        }
        let mut nr = notify_rust::Notification::new();
        nr.appname(captare_core::APP_NAME).summary(&n.summary).body(&n.body);
        #[cfg(windows)]
        nr.app_id(captare_core::APP_ID);
        if let Some(img) = &n.image {
            nr.image_path(&img.to_string_lossy());
        }
        // "default" is the click on the notification itself, not a button.
        for (k, l) in n.actions.iter().filter(|(k, _)| k != "default") {
            nr.action(k, l);
        }
        let handle = nr.show()?;
        log::debug!("notification shown (image: {}, {} action(s))", if n.image.is_some() { "yes" } else { "no" }, n.actions.len());
        // Wait for a click (body or button) on a thread of its own: the handle blocks
        // until the notification is clicked or dismissed.
        std::thread::Builder::new().name("captare-notification".into()).spawn(move || {
            #[cfg(windows)]
            let waited = handle.wait_for_response(move |r: &notify_rust::NotificationResponse| match r {
                notify_rust::NotificationResponse::Default => {
                    log::debug!("notification clicked");
                    on_action("default".into())
                }
                notify_rust::NotificationResponse::Action(key) => {
                    log::debug!("notification button {key} clicked");
                    on_action(key.clone())
                }
                _ => {}
            });
            #[cfg(windows)]
            if let Err(e) = waited {
                log::warn!("clicks on a notification are not noticed: {e}");
            }
            #[cfg(target_os = "macos")]
            handle.wait_for_action(move |key| match key {
                "__closed" => {}
                k => {
                    log::debug!("notification action {k}");
                    on_action(k.to_string())
                }
            });
        })?;
        Ok(())
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use std::collections::HashMap;
    use std::sync::Mutex;
    use std::time::{Duration, Instant};

    use anyhow::Result;
    use zbus::blocking::MessageIterator;
    use zbus::zvariant::Value;
    use zbus::MatchRule;

    use super::{escape_markup, Notification, NoServer};

    /// What the notification server supports (`GetCapabilities`), re-checked a while
    /// after "no server" since a daemon (dunst, mako) may start after us.
    struct Probe {
        at: Instant,
        caps: Option<Vec<String>>,
    }
    static PROBE: Mutex<Option<Probe>> = Mutex::new(None);
    static LOGGED_MISSING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

    pub fn cached() -> Option<Option<Vec<String>>> {
        PROBE.lock().ok()?.as_ref().map(|p| p.caps.clone())
    }

    pub fn capabilities() -> Option<Vec<String>> {
        let mut p = PROBE.lock().ok()?;
        if let Some(pr) = p.as_ref()
            && (pr.caps.is_some() || pr.at.elapsed() < Duration::from_secs(30))
        {
            return pr.caps.clone();
        }
        let caps = (|| {
            let bus = crate::services::session_bus()?;
            let r = bus
                .call_method(Some("org.freedesktop.Notifications"), "/org/freedesktop/Notifications", Some("org.freedesktop.Notifications"), "GetCapabilities", &())
                .map_err(|e| log::debug!("notification server: {e}"))
                .ok()?;
            r.body().deserialize::<Vec<String>>().ok()
        })();
        match &caps {
            Some(c) => {
                log::debug!("notification server capabilities: {}", c.join(", "));
                LOGGED_MISSING.store(false, std::sync::atomic::Ordering::Relaxed);
            }
            None if !LOGGED_MISSING.swap(true, std::sync::atomic::Ordering::Relaxed) => {
                log::warn!("no notification server on the session bus (install one, e.g. dunst, mako or swaync, if your desktop has none); errors will be shown in a window instead");
            }
            None => {}
        }
        *p = Some(Probe { at: Instant::now(), caps: caps.clone() });
        caps
    }

    pub fn show(n: Notification, on_action: impl FnOnce(String) + Send + 'static) -> Result<()> {
        let Some(caps) = capabilities() else { return Err(NoServer.into()) };
        let has = |c: &str| caps.iter().any(|x| x == c);
        let conn = crate::services::session_bus().ok_or(NoServer)?;
        let mut hints: HashMap<&str, Value<'_>> = HashMap::new();
        hints.insert("desktop-entry", Value::from(captare_core::APP_ID));
        // Servers ignore hints they don't know (spec), so the image needs no capability.
        let image_uri = n.image.as_ref().filter(|p| p.is_file()).map(|p| crate::util::file_uri(p));
        if let Some(u) = &image_uri {
            hints.insert("image-path", Value::from(u.as_str()));
        }
        // Buttons only where the server shows them; elsewhere the body says enough.
        let use_actions = has("actions") && !n.actions.is_empty();
        let mut actions: Vec<&str> = Vec::new();
        if use_actions {
            for (k, l) in &n.actions {
                actions.push(k);
                actions.push(l);
            }
        }
        // Markup escapes would show literally on servers without body markup.
        let body = if has("body-markup") { escape_markup(&n.body) } else { n.body.clone() };

        // Subscribe before sending so no signal is missed.
        let iter = if use_actions {
            let rule = MatchRule::builder()
                .msg_type(zbus::message::Type::Signal)
                .interface("org.freedesktop.Notifications")?
                .path("/org/freedesktop/Notifications")?
                .build();
            Some(MessageIterator::for_match_rule(rule, &conn, Some(16))?)
        } else {
            None
        };
        let reply = conn.call_method(
            Some("org.freedesktop.Notifications"),
            "/org/freedesktop/Notifications",
            Some("org.freedesktop.Notifications"),
            "Notify",
            &(captare_core::APP_NAME, 0u32, captare_core::APP_ID, n.summary.as_str(), body.as_str(), actions, hints, -1i32),
        );
        let reply = match reply {
            Ok(r) => r,
            Err(e) => {
                // The server went away: probe again next time.
                log::debug!("the notification server did not take a notification: {e}");
                if let Ok(mut p) = PROBE.lock() {
                    *p = None;
                }
                return Err(anyhow::Error::from(e).context(NoServer));
            }
        };
        let id: u32 = reply.body().deserialize()?;
        log::debug!("notification {id} shown (image: {}, {} action(s){})", if image_uri.is_some() { "yes" } else { "no" }, n.actions.len(), if use_actions { "" } else { ", without buttons" });
        // Only the notification server that answered may trigger actions: any other
        // session-bus peer could otherwise forge `ActionInvoked` for our id.
        let server = reply.header().sender().map(|s| s.to_string());
        if let Some(iter) = iter {
            std::thread::Builder::new().name("captare-notify".into()).spawn(move || {
                let deadline = Instant::now() + Duration::from_secs(600);
                for msg in iter {
                    if Instant::now() > deadline {
                        break;
                    }
                    let Ok(msg) = msg else { break };
                    let h = msg.header();
                    if server.is_some() && h.sender().map(|s| s.to_string()) != server {
                        continue;
                    }
                    match h.member().map(|m| m.as_str()) {
                        Some("ActionInvoked") => {
                            if let Ok((nid, key)) = msg.body().deserialize::<(u32, String)>()
                                && nid == id
                            {
                                log::debug!("notification {id}: action {key}");
                                on_action(key);
                                break;
                            }
                        }
                        Some("NotificationClosed") => {
                            if let Ok((nid, _)) = msg.body().deserialize::<(u32, u32)>()
                                && nid == id
                            {
                                break;
                            }
                        }
                        _ => {}
                    }
                }
            })?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn markup() {
        assert_eq!(super::escape_markup("<b>a&b</b>"), "&lt;b&gt;a&amp;b&lt;/b&gt;");
    }
}
