//! Optional freedesktop icon themes (Breeze, Papirus, …) for the UI icons.
//!
//! Captare ships its own icon set (the default). The user may instead pick "System"
//! (the desktop's current icon theme, e.g. Plasma's) or any installed theme. Each
//! Captare icon name maps to standard freedesktop icon names; anything a theme lacks
//! falls back to the built-in icon.

use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};
use std::sync::{Mutex, RwLock};

/// `"captare"` (built-in), `"system"`, or an icon theme directory name.
static CURRENT: RwLock<String> = RwLock::new(String::new());
/// `(theme, icon name)` → resolved icon file (`None`: not in that theme).
type IconCache = HashMap<(String, String), Option<PathBuf>>;
static CACHE: Mutex<Option<IconCache>> = Mutex::new(None);

pub const BUILTIN: &str = "captare";
pub const SYSTEM: &str = "system";

/// `active()` resolved once per `set()`: it is called for every icon on every frame,
/// and resolving "system" reads the desktop's config files.
static RESOLVED: RwLock<Option<Option<String>>> = RwLock::new(None);

pub fn set(theme: &str) {
    if let Ok(mut c) = CURRENT.write() {
        *c = theme.to_string();
    }
    if let Ok(mut r) = RESOLVED.write() {
        *r = None;
    }
    if let Ok(mut c) = CACHE.lock() {
        *c = None;
    }
}

/// The effective theme directory name, or `None` for built-in icons.
pub fn active() -> Option<String> {
    if let Some(r) = RESOLVED.read().ok().and_then(|r| r.clone()) {
        return r;
    }
    let r = resolve_active();
    if let Ok(mut c) = RESOLVED.write() {
        *c = Some(r.clone());
    }
    r
}

/// The theme file to draw for a Captare icon name, or `None` to use the built-in icon.
pub fn active_path(name: &str) -> Option<gpui::SharedString> {
    let theme = active()?;
    resolve(&theme, name).map(|p| gpui::SharedString::from(p.to_string_lossy().into_owned()))
}

fn resolve_active() -> Option<String> {
    let t = CURRENT.read().map(|c| c.clone()).unwrap_or_default();
    let r = match t.as_str() {
        "" | BUILTIN => None,
        SYSTEM => system_theme(),
        other => Some(other.to_string()),
    };
    match &r {
        None => log::debug!("icons: Captare's own (setting {t:?})"),
        Some(n) if theme_dir(n).is_none() => log::warn!("icon theme {n} (setting {t:?}) isn't installed; Captare's own icons are used"),
        Some(n) => log::debug!("icons: theme {n} (setting {t:?})"),
    }
    r
}

/// [`system_theme`], re-read at most every few seconds (for UI that renders often).
pub fn system_theme_cached() -> Option<String> {
    static CACHE: Mutex<Option<(std::time::Instant, Option<String>)>> = Mutex::new(None);
    let mut c = CACHE.lock().ok()?;
    if let Some((at, v)) = c.as_ref()
        && at.elapsed() < std::time::Duration::from_secs(5)
    {
        return v.clone();
    }
    let v = system_theme();
    *c = Some((std::time::Instant::now(), v.clone()));
    v
}

/// The desktop's configured icon theme: Plasma's kdeglobals; on GTK desktops the one
/// from GSettings / xfconf (probed in the background at start, see
/// [`crate::theme::probe`]); else GTK's settings.ini; else Breeze when installed.
pub fn system_theme() -> Option<String> {
    #[cfg(target_os = "linux")]
    {
        let config = captare_core::paths::config_home();
        let kde = captare_capture::desktop() == captare_capture::Desktop::Kde;
        let probed = crate::theme::look().and_then(|l| l.icon_theme).filter(|t| theme_dir(t).is_some());
        let read = |p: PathBuf, section: &str, key: &str| -> Option<String> {
            let text = std::fs::read_to_string(p).ok()?;
            let mut in_section = false;
            for line in text.lines() {
                let line = line.trim();
                if line.starts_with('[') {
                    in_section = line == format!("[{section}]");
                } else if in_section
                    && let Some((k, v)) = line.split_once('=')
                    && k.trim() == key
                {
                    return Some(v.trim().to_string()).filter(|v| !v.is_empty());
                }
            }
            None
        };
        kde.then(|| read(config.join("kdeglobals"), "Icons", "Theme"))
            .flatten()
            .or(probed)
            .or_else(|| read(config.join("gtk-3.0/settings.ini"), "Settings", "gtk-icon-theme-name"))
            .or_else(|| read(config.join("gtk-4.0/settings.ini"), "Settings", "gtk-icon-theme-name"))
            .or_else(|| (!kde).then(|| read(config.join("kdeglobals"), "Icons", "Theme")).flatten())
            .or_else(|| theme_dir("breeze").map(|_| "breeze".to_string()))
    }
    #[cfg(not(target_os = "linux"))]
    None
}

fn icon_roots() -> Vec<PathBuf> {
    let mut roots = vec![captare_core::paths::home().join(".local/share/icons"), captare_core::paths::home().join(".icons")];
    let dirs = std::env::var("XDG_DATA_DIRS").unwrap_or_else(|_| "/usr/local/share:/usr/share".into());
    roots.extend(dirs.split(':').filter(|d| !d.is_empty()).map(|d| Path::new(d).join("icons")));
    roots
}

fn valid_theme_name(name: &str) -> bool {
    if name.is_empty() || name.contains(['/', '\\', ':']) || name.contains("..") {
        return false;
    }
    let mut parts = Path::new(name).components();
    matches!(parts.next(), Some(Component::Normal(_))) && parts.next().is_none()
}

fn theme_dir(name: &str) -> Option<PathBuf> {
    if !valid_theme_name(name) {
        return None;
    }
    icon_roots().into_iter().map(|r| r.join(name)).find(|d| d.join("index.theme").is_file())
}

fn index_value(dir: &Path, key: &str) -> Option<String> {
    let text = std::fs::read_to_string(dir.join("index.theme")).ok()?;
    text.lines()
        .skip_while(|l| l.trim() != "[Icon Theme]")
        .skip(1)
        .take_while(|l| !l.trim_start().starts_with('['))
        .find_map(|l| l.split_once('=').filter(|(k, _)| k.trim() == key).map(|(_, v)| v.trim().to_string()))
}

/// Installed icon themes that contain action icons: `(dir name, display name)`.
pub fn installed() -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    for root in icon_roots() {
        let Ok(rd) = std::fs::read_dir(&root) else {
            continue;
        };
        for e in rd.flatten() {
            let dir = e.path();
            let name = e.file_name().to_string_lossy().into_owned();
            if out.iter().any(|(n, _)| *n == name) || name == "hicolor" || name == "default" {
                continue;
            }
            let dirs = index_value(&dir, "Directories").unwrap_or_default();
            if !dirs.contains("actions") && !dirs.contains("Actions") {
                continue; // cursor-only or app-icon-only themes
            }
            let display = index_value(&dir, "Name").unwrap_or_else(|| name.clone());
            out.push((name, display));
        }
    }
    out.sort_by_key(|a| a.1.to_lowercase());
    out
}

/// Freedesktop names to try for a Captare icon name, in order.
pub fn names(name: &str) -> &'static [&'static str] {
    match name {
        "region" => &["select-rectangular", "transform-crop"],
        "freehand" | "pen" => &["draw-freehand", "draw-brush"],
        "freehand-arrow" => &["draw-arrow", "draw-freehand"],
        "fullscreen" => &["view-fullscreen", "video-display"],
        "monitor" | "test" => &["video-display", "computer"],
        "window" => &["window", "window-new"],
        "history" => &["view-history", "document-open-recent"],
        "home" => &["go-home", "user-home"],
        "record" => &["media-record"],
        "sound" => &["audio-volume-high"],
        "restart" => &["view-refresh", "media-playlist-repeat"],
        "gif" => &["image-gif", "video-x-generic"],
        "stop" => &["media-playback-stop"],
        "scroll" => &["transform-move-vertical", "go-down"],
        "timer" => &["chronometer", "clock"],
        "text" => &["draw-text", "insert-text"],
        "ocr" => &["edit-select-text", "draw-text"],
        "edit" => &["document-edit", "edit-entry"],
        "copy" => &["edit-copy"],
        "save" => &["document-save"],
        "upload" | "cloud" => &["cloud-upload", "folder-cloud", "network-server"],
        "pin" => &["window-pin", "pin"],
        "qr" => &["view-barcode-qr", "view-barcode"],
        "check" => &["dialog-ok-apply", "dialog-ok", "checkmark"],
        "close" => &["window-close", "dialog-close"],
        "archive" => &["application-x-archive", "package-x-generic"],
        "color" => &["color-picker", "color-picker-white"],
        "palette" => &["color-management", "preferences-desktop-color"],
        "ruler" => &["measure", "kruler"],
        "image" | "sticker" => &["image-x-generic", "insert-image"],
        "effects" => &["draw-brush", "format-fill-color", "image-adjust"],
        "folder" => &["folder", "document-open-folder"],
        "settings" => &["configure", "settings-configure"],
        "keyboard" => &["input-keyboard", "preferences-desktop-keyboard"],
        "tasks" => &["view-task", "checkbox"],
        "link" => &["insert-link", "link"],
        "file" => &["text-x-generic", "document-new"],
        "clipboard" => &["edit-paste", "klipper"],
        "hash" => &["document-encrypt", "document-encrypted"],
        "video" => &["video-x-generic", "camera-video"],
        "grid" => &["view-grid", "view-list-icons"],
        "split" => &["view-split-left-right", "view-split-top-bottom"],
        "combine" => &["object-group", "merge"],
        "tools" => &["tools", "applications-utilities", "configure"],
        "undo" => &["edit-undo"],
        "redo" => &["edit-redo"],
        "select" => &["edit-select", "transform-move"],
        "rect" => &["draw-rectangle"],
        "ellipse" => &["draw-ellipse", "draw-circle"],
        "line" => &["draw-line"],
        "arrow" => &["draw-arrow"],
        "highlighter" | "marker" => &["draw-highlight", "format-fill-color"],
        "step" => &["format-list-ordered", "draw-number"],
        "balloon" => &["draw-cloud", "mail-message"],
        "blur" => &["blurfx", "blur"],
        "pixelate" => &["pixelate"],
        "zoom-in" => &["zoom-in"],
        "zoom-out" => &["zoom-out"],
        "fit" => &["zoom-fit-best", "zoom-original"],
        "spotlight" => &["flashlight-on", "contrast"],
        "eraser" => &["draw-eraser", "edit-clear"],
        "crop" => &["transform-crop"],
        "cut" => &["edit-cut"],
        "cursor" => &["input-mouse", "pointer"],
        "trash" => &["edit-delete", "user-trash"],
        "clear" => &["edit-clear-all", "edit-clear"],
        "more" => &["view-more-horizontal", "overflow-menu"],
        "star" => &["starred", "rating", "emblem-favorite"],
        "plus" => &["list-add"],
        "minus" => &["list-remove"],
        "search" => &["edit-find", "search"],
        "network" => &["network-wired", "utilities-system-monitor"],
        "info" => &["help-about", "dialog-information"],
        "open" => &["document-open-remote", "internet-services", "go-next"],
        "chevron-up" => &["arrow-up", "go-up"],
        "chevron-down" => &["arrow-down", "go-down"],
        "sort" => &["view-sort", "view-sort-ascending"],
        "chevron-right" => &["arrow-right", "go-next"],
        "chevron-left" => &["arrow-left", "go-previous"],
        "print" => &["document-print"],
        "bell" => &["notifications", "preferences-desktop-notification"],
        "shield" => &["security-high", "system-lock-screen"],
        "toolbar" => &["configure-toolbars", "view-list-icons"],
        "shadow" => &["object-shadow", "kdenlive-show-effects"],
        "fill" => &["format-fill-color"],
        "bold" => &["format-text-bold"],
        "italic" => &["format-text-italic"],
        "text-outline" => &["format-text-color", "format-text-bold"],
        "drop" => &["document-import", "download"],
        "workflow" => &["run-build", "media-playlist-shuffle"],
        "share" => &["document-share", "emblem-shared"],
        "to-front" => &["object-order-front", "go-top"],
        "to-back" => &["object-order-back", "go-bottom"],
        "rotate-left" => &["object-rotate-left", "transform-rotate"],
        "rotate-right" => &["object-rotate-right", "transform-rotate"],
        "flip-h" => &["object-flip-horizontal"],
        "flip-v" => &["object-flip-vertical"],
        "play" => &["media-playback-start"],
        "pause" => &["media-playback-pause"],
        "bucket" => &["fill-color", "color-fill"],
        "grip" => &["drag-handle", "handle-move"],
        "screen-image" => &["insert-image", "image-x-generic"],
        _ => &[],
    }
}

const SIZES: &[&str] = &["22", "24", "16", "32", "scalable", "symbolic", "48", "22x22", "24x24", "16x16", "32x32"];
const CONTEXTS: &[&str] = &["actions", "places", "devices", "status", "apps", "categories", "mimetypes", "emblems"];

fn find_in_theme(theme: &str, icon: &str, depth: u32) -> Option<PathBuf> {
    let dir = theme_dir(theme)?;
    for size in SIZES {
        for ctx in CONTEXTS {
            // Both layouts exist: <ctx>/<size> (Breeze) and <size>/<ctx> (Adwaita, Papirus).
            for p in [dir.join(ctx).join(size).join(format!("{icon}.svg")), dir.join(size).join(ctx).join(format!("{icon}.svg"))] {
                if p.is_file() {
                    return Some(p);
                }
            }
        }
    }
    if depth < 3 {
        for parent in index_value(&dir, "Inherits").unwrap_or_default().split(',') {
            let parent = parent.trim();
            if parent.is_empty() || parent == "hicolor" || parent == theme {
                continue;
            }
            if let Some(p) = find_in_theme(parent, icon, depth + 1) {
                return Some(p);
            }
        }
    }
    None
}

/// Resolve a Captare icon name in a theme (cached).
pub fn resolve(theme: &str, name: &str) -> Option<PathBuf> {
    let key = (theme.to_string(), name.to_string());
    if let Ok(mut cache) = CACHE.lock() {
        let cache = cache.get_or_insert_with(HashMap::new);
        if let Some(hit) = cache.get(&key) {
            return hit.clone();
        }
        // Oversized files are skipped (an icon is a few KB; this bounds the parser's work).
        let found = names(name).iter().find_map(|c| find_in_theme(theme, c, 0)).filter(|p| std::fs::metadata(p).is_ok_and(|m| m.len() <= 512 * 1024));
        cache.insert(key, found.clone());
        return found;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn changing_theme_clears_both_caches() {
        CACHE.lock().unwrap().get_or_insert_with(HashMap::new).insert(("old".into(), "effects".into()), None);
        *RESOLVED.write().unwrap() = Some(Some("old".into()));
        set(BUILTIN);
        assert!(CACHE.lock().unwrap().is_none());
        assert!(RESOLVED.read().unwrap().is_none());
    }

    #[test]
    fn theme_names_cannot_escape_icon_roots() {
        for good in ["breeze", "My Theme", "hicolor"] {
            assert!(valid_theme_name(good), "{good}");
        }
        for bad in ["", ".", "..", "../theme", "a/b", "a\\b", "C:\\Temp\\theme", "C:theme", "\\\\server\\share\\theme", "/tmp/theme"] {
            assert!(!valid_theme_name(bad), "{bad}");
        }
    }

    #[test]
    fn effects_fallback_is_not_a_favorite_or_score_icon() {
        let effects = names("effects");
        assert!(effects.contains(&"image-adjust"));
        assert!(!effects.contains(&"games-highscores"));
        assert!(!effects.contains(&"starred") && !effects.contains(&"emblem-favorite"));
    }
}
