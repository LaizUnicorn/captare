//! The image files opened in the editor before.

use std::path::PathBuf;

use gpui::{App, AppContext as _};

const MOST: usize = 12;

fn file() -> PathBuf {
    captare_core::paths::data_dir().join("recent-images.json")
}

pub(super) fn list() -> Vec<PathBuf> {
    std::fs::read(file()).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

fn with(mut list: Vec<PathBuf>, p: PathBuf) -> Vec<PathBuf> {
    list.retain(|q| *q != p);
    list.insert(0, p);
    list.truncate(MOST);
    list
}

fn save(list: &[PathBuf]) {
    let json = serde_json::to_vec(list).unwrap_or_default();
    if let Err(e) = captare_core::fsutil::atomic_write(&file(), &json, 0o600) {
        log::warn!("cannot save the list of recent images: {e:#}");
    }
}

pub(super) fn add(p: PathBuf, cx: &mut App) {
    cx.background_spawn(async move { save(&with(list(), p)) }).detach();
}

/// Forget the list (the pictures themselves stay where they are).
pub(super) fn clear() {
    save(&[]);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn newest_first_without_doubles() {
        let mut l = Vec::new();
        for i in 0..20 {
            l = with(l, format!("{i}.png").into());
        }
        l = with(l, "15.png".into());
        assert_eq!((l.len(), l[0].to_str(), l[1].to_str()), (MOST, Some("15.png"), Some("19.png")));
    }
}
