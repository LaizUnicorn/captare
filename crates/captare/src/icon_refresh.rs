//! Captare's icon in the desktop after an update. Icon files belong to the package, but two
//! things keep an old drawing on the screen: KDE's panel has the icons it loaded in memory
//! until it is told that icons changed, and a copy in the user's own icon folder (an earlier
//! `scripts/install.sh`, a program that integrates AppImages) goes before the package's.

use std::path::{Path, PathBuf};

use anyhow::Result;
use gpui::AppContext as _;

const SIZED: [(&str, &str); 6] = [
    ("16x16", include_str!("../../../assets/icons/captare-16.svg")),
    ("22x22", include_str!("../../../assets/icons/captare-22.svg")),
    ("24x24", include_str!("../../../assets/icons/captare-24.svg")),
    ("32x32", include_str!("../../../assets/icons/captare-32.svg")),
    ("48x48", include_str!("../../../assets/icons/captare-48.svg")),
    ("scalable", include_str!("../../../assets/icons/captare.svg")),
];

/// Once per version, in the background.
pub fn start(cx: &mut gpui::App) {
    if !crate::updater::first_run_of_this_version() {
        return;
    }
    cx.background_spawn(async {
        let n = update_copies(&icon_folders());
        if n > 0 {
            log::info!("{n} old icon file(s) of Captare in the user's icon folder replaced");
        }
        if captare_capture::services::current() == captare_capture::Desktop::Kde
            && let Err(e) = tell_plasma()
        {
            log::debug!("KDE wasn't told that Captare's icon changed: {e:#}");
        }
    })
    .detach();
}

/// The user's own folders of the fallback icon theme.
fn icon_folders() -> Vec<PathBuf> {
    let home = captare_core::paths::home();
    let data = std::env::var_os("XDG_DATA_HOME").map(PathBuf::from).filter(|p| p.is_absolute()).unwrap_or_else(|| home.join(".local/share"));
    vec![data.join("icons/hicolor"), home.join(".icons/hicolor")]
}

/// Bring the copies of Captare's icon that are there up to date; none is added.
fn update_copies(folders: &[PathBuf]) -> usize {
    let mut n = 0;
    for size in folders.iter().filter_map(|f| std::fs::read_dir(f).ok()).flatten().flatten() {
        let name = size.file_name().to_string_lossy().into_owned();
        let apps = size.path().join("apps");
        let svg = SIZED.iter().find(|(s, _)| *s == name).map(|(_, svg)| svg.as_bytes().to_vec());
        let png = || {
            let side = name.split_once('x').filter(|(a, b)| a == b).and_then(|(a, _)| a.parse::<u32>().ok()).filter(|s| (8..=1024).contains(s))?;
            captare_image::encode::encode_png(&crate::icon::draw(side, false)).ok()
        };
        for (ext, now) in [("svg", svg), ("png", png())] {
            let file = apps.join(format!("{}.{ext}", captare_core::APP_ID));
            let Some(now) = now.filter(|_| is_own_file(&file)) else { continue };
            if std::fs::read(&file).is_ok_and(|old| old != now) {
                match captare_core::fsutil::atomic_write(&file, &now, 0o644) {
                    Ok(()) => n += 1,
                    Err(e) => log::warn!("{} still has an old icon of Captare: {e:#}", file.display()),
                }
            }
        }
    }
    n
}

/// A file, not a link to one the user keeps elsewhere.
fn is_own_file(p: &Path) -> bool {
    std::fs::symlink_metadata(p).is_ok_and(|m| m.is_file())
}

/// What KDE's settings send when the icon theme changes: every program drops the icons it has
/// in memory. The list of programs is read again after it, so the panel takes the new icon.
fn tell_plasma() -> Result<()> {
    let bus = zbus::blocking::Connection::session()?;
    // One signal for each of KIconLoader's groups.
    for group in 0..6i32 {
        bus.emit_signal(None::<&str>, "/KIconLoader", "org.kde.KIconLoader", "iconChanged", &(group,))?;
    }
    // (An older Plasma, or a sandbox without it: the signals alone then have to do.)
    let null = std::process::Stdio::null;
    std::process::Command::new("kbuildsycoca6").arg("--noincremental").stdin(null()).stdout(null()).stderr(null()).status()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn old_copies_of_the_icon_are_replaced() {
        let dir = std::env::temp_dir().join(format!("captare-icons-{}", std::process::id()));
        let put = |p: &str| {
            let f = dir.join(p);
            std::fs::create_dir_all(f.parent().unwrap()).unwrap();
            std::fs::write(&f, "old").unwrap();
            f
        };
        let id = captare_core::APP_ID;
        let svg = put(&format!("48x48/apps/{id}.svg"));
        let png = put(&format!("256x256/apps/{id}.png"));
        let other = put("48x48/apps/other.svg");
        let folders = [dir.clone(), dir.join("missing")];
        assert_eq!(update_copies(&folders), 2);
        assert_eq!(std::fs::read_to_string(&svg).unwrap(), SIZED[4].1);
        assert_eq!(captare_image::encode::open(&png).unwrap().width(), 256);
        assert_eq!(std::fs::read_to_string(&other).unwrap(), "old");
        assert!(!dir.join(format!("48x48/apps/{id}.png")).exists());
        // Nothing left to do the next time.
        assert_eq!(update_copies(&folders), 0);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
