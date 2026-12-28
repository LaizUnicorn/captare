//! A copy of Captare that keeps everything in its own folder, on a USB stick for example.
//! What makes a copy portable is the folder [`captare_core::paths::PORTABLE`] beside it.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use captare_core::{paths, programs};
use gpui::{App, AppContext as _};

use crate::i18n::tr;

/// Whether this copy can be copied as it is: on Linux its files are spread over the system,
/// unless it is an AppImage.
pub fn possible() -> bool {
    paths::portable_dir().is_none() && (cfg!(windows) || programs::appimage().is_some())
}

/// Ask for a folder and make a portable copy in it.
pub fn ask(cx: &mut App) {
    cx.spawn(async move |cx| {
        let r = cx
            .background_spawn(async move {
                let Some(to) = crate::ui::dialogs::open_file_dialog(tr("Where to Put the Portable Copy"), false, true, &[])?.into_iter().next() else { return Ok(None) };
                let from = match programs::appimage() {
                    Some(a) => vec![a],
                    None => program_files(programs::current_exe()?.parent().context("no program folder")?)?,
                };
                copy(&from, &to).map(Some)
            })
            .await;
        cx.update(|cx| match r {
            Ok(Some(dir)) => {
                crate::pipeline::notify_text(tr("Portable copy ready"), trf!("It is in {path} and keeps its settings and captures there", path = dir.display()), cx);
                cx.background_spawn(async move { crate::trail::failed("cannot open the folder", captare_capture::portal::open_path(&dir)) }).detach();
            }
            Ok(None) => {}
            Err(e) => crate::pipeline::error(tr("Cannot make the portable copy"), &e, cx),
        });
    })
    .detach();
}

/// Captare's own files in its folder: nothing else that may lie there.
fn program_files(dir: &Path) -> Result<Vec<PathBuf>> {
    let own = ["captare.exe", "captare.com", "captare-media.exe", "LICENSE.txt", "NOTICE.txt", "licenses"];
    let found: Vec<_> = own.iter().map(|n| dir.join(n)).filter(|p| p.exists()).collect();
    if !found.iter().any(|p| p.ends_with("captare.exe")) {
        bail!("captare.exe is not in {}", dir.display());
    }
    Ok(found)
}

/// Copy `files` into a new folder in `to`; never into one that exists.
fn copy(files: &[PathBuf], to: &Path) -> Result<PathBuf> {
    let dir = (1..100)
        .map(|n| to.join(if n == 1 { "Captare Portable".to_string() } else { format!("Captare Portable {n}") }))
        .find_map(|d| match std::fs::create_dir(&d) {
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => None,
            r => Some(r.map(|()| d)),
        })
        .context("too many portable copies in this folder")?
        .with_context(|| format!("creating a folder in {}", to.display()))?;
    for f in files {
        copy_into(f, &dir)?;
    }
    // Last: a copy that failed half way must not look like a working one.
    std::fs::create_dir(dir.join(paths::PORTABLE))?;
    Ok(dir)
}

fn copy_into(from: &Path, dir: &Path) -> Result<()> {
    let to = dir.join(from.file_name().context("no file name")?);
    if from.is_dir() {
        std::fs::create_dir(&to)?;
        for e in std::fs::read_dir(from)? {
            copy_into(&e?.path(), &to)?;
        }
        return Ok(());
    }
    std::fs::copy(from, &to).map(drop).with_context(|| format!("copying {}", from.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_copy_never_goes_into_a_folder_that_exists() {
        let t = tempfile::tempdir().unwrap();
        let (from, to) = (t.path().join("app"), t.path().join("stick"));
        std::fs::create_dir_all(from.join("licenses")).unwrap();
        std::fs::create_dir_all(to.join("Captare Portable")).unwrap();
        std::fs::write(to.join("Captare Portable/mine.txt"), "mine").unwrap();
        for (n, text) in [("captare.exe", "program"), ("licenses/a.txt", "license"), ("unins000.exe", "no")] {
            std::fs::write(from.join(n), text).unwrap();
        }
        let dir = copy(&program_files(&from).unwrap(), &to).unwrap();
        assert_eq!(dir, to.join("Captare Portable 2"));
        assert!(dir.join("licenses/a.txt").is_file() && dir.join(paths::PORTABLE).is_dir() && !dir.join("unins000.exe").exists());
        assert_eq!(std::fs::read_dir(to.join("Captare Portable")).unwrap().count(), 1);
    }
}
