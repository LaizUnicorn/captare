//! Facts about this copy of Captare and the system it runs on, for the start of the log,
//! crash reports and the Debug menu's reports. Never passwords, keys, tokens or captures.

use std::fmt::Write as _;
use std::path::Path;

use captare_core::Config;
use captare_core::geometry::Layout;
use gpui::App;

use crate::state::AppState;

/// The operating system's name and version.
pub fn system() -> String {
    static OS: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    OS.get_or_init(|| format!("{}, {}", os_name(), std::env::consts::ARCH)).clone()
}

#[cfg(windows)]
fn os_name() -> String {
    use windows::Win32::System::Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_DWORD, RRF_RT_REG_SZ, RegGetValueW};
    use windows::core::{HSTRING, w};
    let key = w!(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion");
    let text = |name: &str| {
        let mut buf = [0u16; 128];
        let mut len = std::mem::size_of_val(&buf) as u32;
        // SAFETY: the buffer and its size in bytes belong together.
        let ok = unsafe { RegGetValueW(HKEY_LOCAL_MACHINE, key, &HSTRING::from(name), RRF_RT_REG_SZ, None, Some(buf.as_mut_ptr().cast()), Some(&mut len)) };
        ok.is_ok().then(|| String::from_utf16_lossy(&buf[..(len as usize / 2).saturating_sub(1)]))
    };
    let mut patch = 0u32;
    let mut len = 4u32;
    // SAFETY: a DWORD value into a u32.
    let _ = unsafe { RegGetValueW(HKEY_LOCAL_MACHINE, key, w!("UBR"), RRF_RT_REG_DWORD, None, Some((&raw mut patch).cast()), Some(&mut len)) };
    let build = text("CurrentBuildNumber").unwrap_or_default();
    // Windows 11 still calls itself Windows 10 here.
    let name = text("ProductName").unwrap_or_else(|| "Windows".into());
    let name = if build.parse::<u32>().is_ok_and(|b| b >= 22000) { name.replace("Windows 10", "Windows 11") } else { name };
    format!("{name} {} (build {build}.{patch})", text("DisplayVersion").unwrap_or_default())
}

#[cfg(target_os = "macos")]
fn os_name() -> String {
    let ask = |what: &str| {
        let out = std::process::Command::new("/usr/bin/sw_vers").arg(what).output().ok()?;
        Some(String::from_utf8_lossy(&out.stdout).trim().to_string()).filter(|s| !s.is_empty())
    };
    match (ask("-productVersion"), ask("-buildVersion")) {
        (Some(v), Some(b)) => format!("macOS {v} (build {b})"),
        (v, _) => format!("macOS {}", v.unwrap_or_default()),
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
fn os_name() -> String {
    let release = std::fs::read_to_string("/etc/os-release").unwrap_or_default();
    let name = release.lines().find_map(|l| l.strip_prefix("PRETTY_NAME=")).map(|v| v.trim_matches('"').to_string()).unwrap_or_else(|| std::env::consts::OS.into());
    match std::fs::read_to_string("/proc/sys/kernel/osrelease") {
        Ok(k) => format!("{name}, kernel {}", k.trim()),
        Err(_) => name,
    }
}

/// First lines of the log and of crash reports.
pub fn about() -> String {
    let exe = std::env::current_exe().map(|p| p.display().to_string()).unwrap_or_else(|e| e.to_string());
    format!(
        "Captare {}{} ({:?} install)\nSystem: {}\nProgram: {exe}\nProcess: {}, started {}",
        crate::updater::current(),
        if cfg!(debug_assertions) { " debug build" } else { "" },
        crate::updater::install_kind(),
        system(),
        std::process::id(),
        chrono::Local::now().format("%Y-%m-%d %H:%M:%S %:z")
    )
}

fn yes(b: bool) -> &'static str {
    if b { "yes" } else { "no" }
}

/// The settings that matter when something doesn't work.
pub fn settings(c: &Config) -> String {
    let u = &c.upload;
    let g = &c.general;
    let mut s = String::new();
    let mut add = |k: &str, v: String| {
        let _ = writeln!(s, "{k}: {v}");
    };
    let t = &c.task;
    add("Destinations", format!("images {}, text {}, files {}, links {}, sharing {}", t.image_destination, t.text_destination, t.file_destination, t.url_shortener, c.share_service));
    if !t.fallbacks.is_empty() {
        add("Fallback destinations", format!("{:?}", t.fallbacks));
    }
    add("After capture", format!("{:?}", t.after_capture));
    add("After upload", format!("{:?}", t.after_upload));
    add("Uploads", format!("timeout {} s, proxy {}, insecure HTTP allowed {}", u.timeout_secs, if u.proxy.as_deref().is_some_and(|p| !p.trim().is_empty()) { "set" } else { "none" }, yes(u.allow_insecure_http)));
    add("Capture", format!("backend {:?}, cursor {}, delay {} s", c.capture.backend, yes(c.capture.show_cursor), t.capture_delay));
    add("Hotkeys", format!("{}, backend {:?}, {} workflows ({} on)", if g.hotkeys_enabled { "on" } else { "off" }, g.hotkey_backend, c.workflows.len(), c.workflows.iter().filter(|w| w.enabled).count()));
    add("General", format!("language {}, theme {:?}, tray icon {}, notifications {}, update check {}", g.language, g.theme, yes(g.show_tray_icon), yes(g.show_notifications), yes(g.check_updates)));
    add("Archive", if c.archive.enabled { "on" } else { "off" }.into());
    add("Watch folders", c.watch_folders.len().to_string());
    add("Log", format!("files {}, {:?}, kept {} days", yes(c.logging.enabled), c.logging.detail, c.logging.keep_days));
    s
}

/// Whether Captare can write into `dir`, and the room there.
fn folder(dir: &Path) -> String {
    let state = match std::fs::metadata(dir) {
        Ok(m) if !m.is_dir() => "is not a folder".to_string(),
        Ok(m) if m.permissions().readonly() && !cfg!(windows) => "read-only".into(),
        Ok(_) => "there".into(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => "not made yet".into(),
        Err(e) => e.to_string(),
    };
    let free = captare_core::fsutil::free_space(dir).map(|b| format!(", {:.1} GB free", b as f64 / 1e9)).unwrap_or_default();
    format!("{} ({state}{free})", dir.display())
}

/// What the programs and folders Captare uses are like. Touches the disk.
pub fn surroundings(c: &Config) -> String {
    let mut s = String::new();
    let media = match captare_core::programs::media() {
        Ok(p) => p.display().to_string(),
        Err(_) => "not found".into(),
    };
    let _ = writeln!(s, "Media helper: {media}");
    let _ = writeln!(s, "Tesseract: {}", if captare_tools::ocr::is_available() { "found" } else { "not found" });
    for (name, dir) in [
        ("Screenshots", c.output.screenshots_dir.clone()),
        ("Settings", captare_core::paths::config_dir()),
        ("Data", captare_core::paths::data_dir()),
        ("Cache", captare_core::paths::cache_dir()),
    ] {
        let _ = writeln!(s, "{name} folder: {}", folder(&dir));
    }
    for (k, v) in captare_capture::diagnostics() {
        let _ = writeln!(s, "{k}: {v}");
    }
    s
}

/// The monitors, as the capture code sees them.
pub fn monitors(layout: &Layout) -> String {
    let mut s = String::new();
    for (i, m) in layout.monitors.iter().enumerate() {
        let (sx, sy) = m.scale_xy();
        let _ = writeln!(s, "Monitor {}{}: {} ({})", i + 1, if m.primary { ", primary" } else { "" }, m.name, m.description);
        let _ = writeln!(s, "  Resolution: {}×{} pixels", m.physical_width, m.physical_height);
        let _ = writeln!(s, "  Position and size: {}, {}, {}×{}", m.logical.x, m.logical.y, m.logical.w, m.logical.h);
        let _ = writeln!(s, "  Scaling: {:.0} % (measured {sx:.3}×{sy:.3})", m.scale * 100.0);
        if m.refresh_mhz > 0 {
            let _ = writeln!(s, "  Refresh rate: {:.2} Hz", f64::from(m.refresh_mhz) / 1000.0);
        }
    }
    let b = layout.bounds();
    let _ = write!(s, "Whole desktop: {}, {}, {}×{}", b.x, b.y, b.w, b.h);
    s
}

/// Where Captare's window system sees the displays (it can differ from [`monitors`]).
pub fn displays(cx: &App) -> String {
    let mut s = String::new();
    for (i, d) in cx.displays().iter().enumerate() {
        let b = d.bounds();
        let _ = writeln!(s, "Display {}: {:.0}, {:.0}, {:.0}×{:.0}", i + 1, f32::from(b.origin.x), f32::from(b.origin.y), f32::from(b.size.width), f32::from(b.size.height));
    }
    s
}

/// The running app's state, from the UI thread.
pub fn running(cx: &App) -> String {
    let st = AppState::get(cx);
    let backend = match st.capturer.try_lock() {
        Ok(c) => c.as_ref().map_or("not started".into(), |c| c.backend_name().to_string()),
        Err(_) => "busy".into(),
    };
    let hotkeys = st.hotkeys.as_ref().map(|h| h.backend_name().to_string()).unwrap_or_else(|| crate::app::hotkey_error().map_or("off".into(), |e| format!("failed: {e:?}")));
    format!(
        "Capture backend: {backend}\nHotkeys: {hotkeys}\nRecording: {}\nCustom uploaders and destinations: {}\n",
        yes(crate::ui::recording::is_recording(cx)),
        st.registry.all().len()
    )
}
