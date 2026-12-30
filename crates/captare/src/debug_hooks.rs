//! Debug-build environment hooks (`CAPTARE_TEST_*`) used for visual checks without
//! input injection or file dialogs.
//!
//! Every accessor reads the environment only in debug builds; in release builds they
//! report "unset", so the hooks compile to no-ops.

#![cfg_attr(not(debug_assertions), allow(dead_code))]

use std::path::PathBuf;

/// Updater: pretend to be this version (e.g. `0.1.0`, to be offered the latest release).
pub const VERSION: &str = "CAPTARE_TEST_VERSION";
/// Updater: read the changelog of the new version from this file instead of GitHub.
pub const CHANGELOG: &str = "CAPTARE_TEST_CHANGELOG";
/// Colon-separated files preloaded into tool windows.
pub const FILES: &str = "CAPTARE_TEST_FILES";
/// `WxH`: open the main window at this size.
pub const WINDOW: &str = "CAPTARE_TEST_WINDOW";
/// `name[:index]`: open a main window flyout (and submenu) on start.
pub const MENU: &str = "CAPTARE_TEST_MENU";
/// History entry index to open in the main window's preview.
pub const HISTORY_PREVIEW: &str = "CAPTARE_TEST_HISTORY_PREVIEW";
/// History preview: zoom by this factor (around the view centre) once shown.
pub const PREVIEW_ZOOM: &str = "CAPTARE_TEST_PREVIEW_ZOOM";
/// Text tools (QR code): preload this text once.
pub const TEXT: &str = "CAPTARE_TEST_TEXT";
/// Editor: preselect a tool key or open `image-menu` / `color-menu`.
pub const EDITOR: &str = "CAPTARE_TEST_EDITOR";
/// Overlay: add sample annotations.
pub const OVERLAY_ANNOTATE: &str = "CAPTARE_TEST_OVERLAY_ANNOTATE";
/// Overlay: tool key selected after the sample annotations.
pub const OVERLAY_TOOL: &str = "CAPTARE_TEST_OVERLAY_TOOL";
/// Overlay: confirm the selection after this many milliseconds.
pub const OVERLAY_AUTOCONFIRM_MS: &str = "CAPTARE_TEST_OVERLAY_AUTOCONFIRM_MS";
/// Overlay: with the auto-confirm hook, only select (don't confirm).
pub const OVERLAY_SELECT_ONLY: &str = "CAPTARE_TEST_OVERLAY_SELECT_ONLY";
/// Video player: close the window after this many milliseconds.
pub const CLOSE_MS: &str = "CAPTARE_TEST_CLOSE_MS";
/// Photo editor: apply some sample edits after loading.
pub const PHOTO_FX: &str = "CAPTARE_TEST_PHOTO_FX";
/// Pixel editor: draw a demo image.
pub const PIXEL_DEMO: &str = "CAPTARE_TEST_PIXEL_DEMO";
/// Borderless window tool: toggle the border of its own window.
pub const KWIN_TOGGLE: &str = "CAPTARE_TEST_KWIN_TOGGLE";
/// Mouse highlighter: switch the click effect on and back off.
pub const MOUSE_TOGGLE: &str = "CAPTARE_TEST_MOUSE_TOGGLE";

/// Scrolling capture: `x,y,w,h` (logical) instead of selecting an area on the overlay.
pub const SCROLL_REGION: &str = "CAPTARE_TEST_SCROLL_REGION";

/// Tool windows: run the main action (Combine, Compute, Convert…) once the files from
/// [`FILES`] are preloaded.
pub const RUN: &str = "CAPTARE_TEST_RUN";

/// `X,Y` (screen pixels): open the tray menu there on start, as a right-click on the
/// tray icon at that point does.
pub const TRAY_MENU: &str = "CAPTARE_TEST_TRAY_MENU";

/// `5` or `3.0`: the tray menu opens in this submenu (row numbers from 0).
pub const TRAY_MENU_PATH: &str = "CAPTARE_TEST_TRAY_MENU_PATH";

/// Tool windows: index of the option to preselect (hash algorithm, video preset,
/// index format).
pub const OPTION: &str = "CAPTARE_TEST_OPTION";

/// Custom uploader page, once listed: `test` or `edit` the first (`test:N`: the N-th)
/// valid uploader, `new:T` (template T), `templates` (template chooser), `syntax` (editor
/// with the syntax reference), `prompt-input` / `prompt-select` / `prompt-output` (the
/// dialogs of the interactive syntax functions).
pub const CUSTOM_UPLOADER: &str = "CAPTARE_TEST_CUSTOM_UPLOADER";

/// Destinations page: open the settings panel of this uploader id once.
pub const DESTINATION: &str = "CAPTARE_TEST_DESTINATION";

/// Settings / Hotkey Settings / Workflows / Custom Uploaders pages: shift the page up by this many pixels, to see the
/// lower cards without scrolling.
pub const PAGE_OFFSET: &str = "CAPTARE_TEST_PAGE_OFFSET";

/// Settings page: show this section on its own (its English name, e.g. `History & Storage`).
pub const SETTINGS_SECTION: &str = "CAPTARE_TEST_SETTINGS_SECTION";

/// Home page: scroll the card grid to this row once the history has loaded.
pub const HOME_SCROLL: &str = "CAPTARE_TEST_HOME_SCROLL";

/// Home page: ask to clear the history once it has loaded (the "Clear History" button).
pub const CLEAR_HISTORY: &str = "CAPTARE_TEST_CLEAR_HISTORY";

/// History window: `view[:index[:extra]]` once loaded - view `list`, `grid` or `stats`;
/// select entry `index` (or a range `a-b`); extra `menu` (context menu), `host` / `sort` (drop-downs),
/// `tags` (tag editor) or `delete` (delete confirmation).
pub const HISTORY_WINDOW: &str = "CAPTARE_TEST_HISTORY_WINDOW";

/// Image Effects window: `N` expands effect N; `add` opens the effect list.
pub const EFFECTS: &str = "CAPTARE_TEST_EFFECTS";

/// Image Effects page: open this preset's editor once (`rename:N` instead shows the
/// rename field of preset N).
pub const EFFECTS_PRESET: &str = "CAPTARE_TEST_EFFECTS_PRESET";

/// Settings → Language also lists the pseudo-language (`qps`).
pub const PSEUDO_LANGUAGE: &str = "CAPTARE_TEST_PSEUDO_LANGUAGE";

/// Capture overlay: print one line per frame drawn (monitor, time, window active, cursor)
/// to stderr, to measure the frame rate while the pointer moves.
pub const OVERLAY_FRAMES: &str = "CAPTARE_TEST_OVERLAY_FRAMES";

/// Capture overlay: 1.5 s after it opens, move the cursor along a line at 60 Hz from
/// inside the app (with [`OVERLAY_FRAMES`], measures frame pacing without input).
pub const OVERLAY_GLIDE: &str = "CAPTARE_TEST_OVERLAY_GLIDE";

/// Capture overlay, with [`OVERLAY_ANNOTATE`]: bend the sample arrow, drag it from inside
/// the app and hold it mid-drag for a while (stderr says when), then drop it and cancel,
/// to check that a shape looks the same while it moves.
pub const OVERLAY_DRAG: &str = "CAPTARE_TEST_OVERLAY_DRAG";

/// Capture overlay, with [`OVERLAY_ANNOTATE`]: draw a new shape of this tool key (`h` for
/// Highlight, `r` Rectangle, ...) from inside the app, moving every 6 ms like a 165 Hz
/// mouse, then drop it and cancel. With [`OVERLAY_FRAMES`] each frame says whether the
/// exact patch or the quick outline was drawn.
pub const OVERLAY_DRAW: &str = "CAPTARE_TEST_OVERLAY_DRAW";

/// Set to leave the capture animation and the recording bar visible to screen capture (so a
/// test can grab them); a number also sets the animation's length in milliseconds.
pub const FLASH_VISIBLE: &str = "CAPTARE_TEST_FLASH_VISIBLE";

/// Crash 4 s after the start, to see the report: `panic`, or `native` for an invalid
/// memory access.
pub const CRASH: &str = "CAPTARE_TEST_CRASH";

pub fn crash_soon() {
    let Some(how) = value(CRASH) else { return };
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_secs(4));
        if how == "native" {
            // SAFETY: none, the crash is wanted (debug builds only).
            unsafe { std::ptr::write_volatile(std::ptr::without_provenance_mut::<u8>(16), 1) };
        }
        if how == "panic" {
            // A panic ends only release builds: end this one the same way.
            let _ = std::panic::catch_unwind(|| panic!("crash for testing"));
            std::process::abort();
        }
    });
}

/// Block the UI thread 4 s after the start for this many milliseconds, to see how a freeze
/// is noticed.
pub const FREEZE: &str = "CAPTARE_TEST_FREEZE";

pub fn freeze_soon(cx: &gpui::App) {
    let Some(ms) = value(FREEZE).and_then(|v| v.parse().ok()) else { return };
    cx.spawn(async move |cx| {
        cx.background_executor().timer(std::time::Duration::from_secs(4)).await;
        std::thread::sleep(std::time::Duration::from_millis(ms));
    })
    .detach();
}

/// Whether the capture animation should stay visible to screen capture (debug builds only).
#[cfg(windows)]
pub fn flash_visible_to_capture() -> bool {
    flag(FLASH_VISIBLE)
}

/// The hook's value (debug builds only).
pub fn value(name: &str) -> Option<String> {
    if cfg!(debug_assertions) { std::env::var(name).ok() } else { None }
}

/// Whether the hook is set at all (debug builds only).
pub fn flag(name: &str) -> bool {
    cfg!(debug_assertions) && std::env::var_os(name).is_some()
}

/// The hook's value parsed as `T`.
pub fn parse<T: std::str::FromStr>(name: &str) -> Option<T> {
    value(name).and_then(|v| v.parse().ok())
}

/// Files from [`FILES`] (separated as in PATH, empty entries skipped).
pub fn files() -> Vec<PathBuf> {
    value(FILES).map(|l| split_files(&l)).unwrap_or_default()
}

/// Window size from [`WINDOW`] (`WxH`).
pub fn window_size() -> Option<(f32, f32)> {
    value(WINDOW).and_then(|v| parse_size(&v))
}

fn split_files(list: &str) -> Vec<PathBuf> {
    std::env::split_paths(list).filter(|p| !p.as_os_str().is_empty()).collect()
}

fn parse_size(v: &str) -> Option<(f32, f32)> {
    let (w, h) = v.split_once('x')?;
    Some((w.parse().ok()?, h.parse().ok()?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_file_lists() {
        let (a, b) = if cfg!(windows) { ("C:/a.png", "C:/b c.png") } else { ("/a.png", "/b c.png") };
        let sep = if cfg!(windows) { ';' } else { ':' };
        assert_eq!(split_files(&format!("{a}{sep}{sep}{b}{sep}")), vec![PathBuf::from(a), PathBuf::from(b)]);
        assert!(split_files("").is_empty());
    }

    #[test]
    fn parses_window_sizes() {
        assert_eq!(parse_size("760x480"), Some((760.0, 480.0)));
        assert_eq!(parse_size("760"), None);
        assert_eq!(parse_size("ax480"), None);
    }
}
