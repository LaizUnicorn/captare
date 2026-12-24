//! XDG locations used by Captare.

use std::path::PathBuf;

use directories::{ProjectDirs, UserDirs};

/// Debug builds only: `CAPTARE_TEST_HOME=DIR` gives a development copy its own config,
/// data, cache and runtime folders under DIR, so it runs next to an installed copy. Linux
/// can do this with the XDG variables; Windows and macOS have nothing to redirect.
fn test_home() -> Option<PathBuf> {
    #[cfg(debug_assertions)]
    if let Some(d) = std::env::var_os("CAPTARE_TEST_HOME").filter(|d| !d.is_empty()) {
        return Some(PathBuf::from(d));
    }
    None
}

/// A development copy running with `CAPTARE_TEST_HOME` (debug builds only). Such a copy
/// uploads only to this machine, so a test can never reach a public service by mistake.
pub fn is_test_copy() -> bool {
    test_home().is_some()
}

/// The folder beside the program that makes a copy portable: everything is kept in it.
pub const PORTABLE: &str = "Captare Data";

/// Where a portable copy keeps everything; `None` for an installed one.
pub fn portable_dir() -> Option<&'static PathBuf> {
    static DIR: std::sync::OnceLock<Option<PathBuf>> = std::sync::OnceLock::new();
    DIR.get_or_init(|| {
        let program = crate::programs::appimage().or_else(|| crate::programs::current_exe().ok())?;
        Some(program.parent()?.join(PORTABLE)).filter(|d| d.is_dir())
    })
    .as_ref()
}

/// The variable `--data-dir` sets, so the programs Captare starts use the folder too.
pub const DATA_DIR_VAR: &str = "CAPTARE_DATA_DIR";

/// The one folder that holds everything: a test copy's, the one asked for with
/// `--data-dir`, or a portable copy's. `None`: the system's own places.
fn one_folder() -> Option<PathBuf> {
    test_home()
        .or_else(|| {
            let d = std::env::var_os(DATA_DIR_VAR).map(PathBuf::from)?;
            if d.is_absolute() {
                Some(d)
            } else {
                static WARNED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
                if !WARNED.swap(true, std::sync::atomic::Ordering::Relaxed) {
                    log::warn!("ignoring relative {DATA_DIR_VAR} ({})", d.display());
                }
                None
            }
        })
        .or_else(|| portable_dir().cloned())
}

fn project() -> Option<ProjectDirs> {
    ProjectDirs::from("io.github", "captare", "captare")
}

/// `$XDG_CONFIG_HOME/captare`
pub fn config_dir() -> PathBuf {
    if let Some(h) = one_folder() {
        return h.join("config");
    }
    project()
        .map(|p| p.config_dir().to_path_buf())
        .unwrap_or_else(|| home().join(".config/captare"))
}

/// `$XDG_DATA_HOME/captare` (history database, thumbnails)
pub fn data_dir() -> PathBuf {
    if let Some(h) = one_folder() {
        return h.join("data");
    }
    project()
        .map(|p| p.data_dir().to_path_buf())
        .unwrap_or_else(|| home().join(".local/share/captare"))
}

/// `$XDG_CACHE_HOME/captare` (temporary captures, thumbnails)
pub fn cache_dir() -> PathBuf {
    if let Some(h) = one_folder() {
        return h.join("cache");
    }
    project()
        .map(|p| p.cache_dir().to_path_buf())
        .unwrap_or_else(|| home().join(".cache/captare"))
}

/// Private per-session scratch space: `$XDG_RUNTIME_DIR/captare` on Linux (mode 0700);
/// a `run` folder inside the per-user cache dir elsewhere, never the shared `/tmp`.
pub fn runtime_dir() -> PathBuf {
    // A test copy first: the socket and lock live here, and sharing the installed copy's
    // would hand its commands to that one.
    if is_test_copy() {
        return cache_dir().join("run");
    }
    #[cfg(target_os = "linux")]
    if let Some(d) = std::env::var_os("XDG_RUNTIME_DIR") {
        // A USB stick can't hold sockets: a folder of its own here instead.
        let name = one_folder().map_or_else(|| "captare".into(), |h| {
            use std::hash::{Hash, Hasher};
            let mut n = std::collections::hash_map::DefaultHasher::new();
            h.hash(&mut n);
            format!("captare-{:016x}", n.finish())
        });
        return PathBuf::from(d).join(name);
    }
    cache_dir().join("run")
}

pub fn config_file() -> PathBuf {
    config_dir().join("config.toml")
}

pub fn secrets_file() -> PathBuf {
    config_dir().join("secrets.toml")
}

pub fn custom_uploaders_dir() -> PathBuf {
    config_dir().join("uploaders")
}

pub fn history_db() -> PathBuf {
    data_dir().join("history.sqlite3")
}

pub fn thumbnails_dir() -> PathBuf {
    cache_dir().join("thumbnails")
}

/// Default directory screenshots are saved to: `~/Pictures/Captare`.
pub fn default_screenshots_dir() -> PathBuf {
    if let Some(h) = one_folder() {
        return h.join("screenshots");
    }
    UserDirs::new()
        .and_then(|u| u.picture_dir().map(|p| p.to_path_buf()))
        .unwrap_or_else(|| home().join("Pictures"))
        .join("Captare")
}

/// Default folder for backups: `~/Documents/Captare Backups`.
pub fn default_backups_dir() -> PathBuf {
    if let Some(h) = one_folder() {
        return h.join("backups");
    }
    UserDirs::new()
        .and_then(|u| u.document_dir().map(|p| p.to_path_buf()))
        .unwrap_or_else(|| home().join("Documents"))
        .join("Captare Backups")
}

/// Default directory screen recordings are saved to: `~/Videos/Captare`.
pub fn default_recordings_dir() -> PathBuf {
    if let Some(h) = one_folder() {
        return h.join("recordings");
    }
    UserDirs::new()
        .and_then(|u| u.video_dir().map(|p| p.to_path_buf()))
        .unwrap_or_else(|| home().join("Videos"))
        .join("Captare")
}

/// `$XDG_CONFIG_HOME` (`~/.config`): where desktop-wide files such as autostart entries live.
pub fn config_home() -> PathBuf {
    directories::BaseDirs::new()
        .map(|b| b.config_dir().to_path_buf())
        .unwrap_or_else(|| home().join(".config"))
}

pub fn home() -> PathBuf {
    directories::BaseDirs::new()
        .map(|b| b.home_dir().to_path_buf())
        .unwrap_or_else(|| PathBuf::from("/"))
}
