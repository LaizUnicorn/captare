//! Captare's own copy of FFmpeg.
//!
//! An ffmpeg installed in the system's program folders is used first (see
//! [`captare_core::programs::ffmpeg`]). The Windows installers bring Captare's own copy
//! along, and the Linux packages depend on the system's. Where there is neither (an
//! AppImage or Flatpak, a copy of `captare.exe` alone, a deleted file), the first recording
//! or video tool that needs it fetches a fixed build into Captare's data folder and goes
//! on. The builds and their SHA-256 are built in: any other file is refused.

use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use anyhow::{Context as _, Result, bail};
use futures::StreamExt as _;
use futures::channel::mpsc;
use gpui::App;

use crate::i18n::tr;

/// A build to download.
struct Build {
    /// What `ffmpeg -version` starts with.
    version: &'static str,
    /// The address without the file name.
    url: &'static str,
    file: &'static str,
    sha256: &'static str,
}

/// The build the Windows installers include (packaging/windows/fetch-ffmpeg.ps1 names the
/// same).
#[cfg(windows)]
const BUILD: Option<Build> = Some(Build {
    version: "9.1",
    url: "https://github.com/GyanD/codexffmpeg/releases/download/9.1",
    file: "ffmpeg-9.1-essentials_build.zip",
    sha256: "b9bbbb3acece000cbeec994f856649354e52c773807841e78908374b24d658fd",
});
/// BtbN keeps the last build of each month for two years: to update, take a newer one of
/// those, with the SHA-256 its release page shows. Needs glibc 2.28, less than Captare.
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
const BUILD: Option<Build> = Some(Build {
    version: "n9.1",
    url: "https://github.com/BtbN/FFmpeg-Builds/releases/download/autobuild-2026-11-30-12-45",
    file: "ffmpeg-n9.1-7-gb19b76de55-linux64-gpl-9.1.tar.xz",
    sha256: "1baa4ab43583a6c9882e7c7e61ed3bf16f8f09254c9a4265d616c30fe1fdf173",
});
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
const BUILD: Option<Build> = Some(Build {
    version: "n9.1",
    url: "https://github.com/BtbN/FFmpeg-Builds/releases/download/autobuild-2026-11-30-12-45",
    file: "ffmpeg-n9.1-7-gb19b76de55-linuxarm64-gpl-9.1.tar.xz",
    sha256: "4d1269102e02fc809d6564c8c914b955e8210c7cda4a0ae6abaa8601a6388c0f",
});
#[cfg(not(any(windows, all(target_os = "linux", any(target_arch = "x86_64", target_arch = "aarch64")))))]
const BUILD: Option<Build> = None;

const PROGRAM: &str = if cfg!(windows) { "ffmpeg.exe" } else { "ffmpeg" };

enum Progress {
    Started,
    Done,
}

static PROGRESS: OnceLock<mpsc::UnboundedSender<Progress>> = OnceLock::new();

/// From now on a missing ffmpeg is downloaded when something needs it.
pub fn register() {
    if BUILD.is_some() {
        captare_core::programs::on_missing_ffmpeg(|| fetch().map_err(|e| format!("{e:#}")));
    }
}

/// Say so when a download starts and ends (the app; commands only log it).
pub fn announce(cx: &mut App) {
    let (tx, mut rx) = mpsc::unbounded();
    if PROGRESS.set(tx).is_err() {
        return;
    }
    cx.spawn(async move |cx| {
        while let Some(p) = rx.next().await {
            cx.update(|cx| match p {
                Progress::Started => crate::pipeline::notify_text(tr("Downloading FFmpeg…"), tr("Recording and the video tools need it. This happens only once."), cx),
                Progress::Done => crate::pipeline::notify_text(tr("FFmpeg is ready"), "", cx),
            });
        }
    })
    .detach();
}

fn tell(p: Progress) {
    if let Some(tx) = PROGRESS.get() {
        let _ = tx.unbounded_send(p);
    }
}

/// Download ffmpeg into [`captare_core::programs::downloads_dir`]. Blocks; a second caller
/// waits for the first one's download.
fn fetch() -> Result<PathBuf> {
    static ONE: Mutex<()> = Mutex::new(());
    let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(p) = captare_core::programs::installed_ffmpeg() {
        return Ok(p);
    }
    let build = BUILD.context("there is no FFmpeg to download for this system")?;
    log::info!("FFmpeg is missing: downloading {}", build.file);
    tell(Progress::Started);
    let settings = captare_core::Config::load_strict().map(|c| c.upload).unwrap_or_default();
    let exe = fetch_into(&build, &captare_core::programs::downloads_dir(), &settings).context("FFmpeg is missing and could not be downloaded")?;
    log::info!("FFmpeg {} is in {}", build.version, exe.display());
    tell(Progress::Done);
    Ok(exe)
}

fn fetch_into(build: &Build, dir: &Path, settings: &captare_core::config::UploadSettings) -> Result<PathBuf> {
    std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    let archive = dir.join(build.file);
    let agent = crate::updater::agent(settings, Duration::from_secs(30 * 60))?;
    crate::updater::download(&agent, build.file, &format!("{}/{}", build.url, build.file), build.sha256, &archive)?;
    let r = unpack(&archive, dir);
    let _ = std::fs::remove_file(&archive);
    r
}

/// Take the program and its licence files out of the archive. The program comes last and
/// under another name until it is whole, so a half-written one is never found.
fn unpack(archive: &Path, dir: &Path) -> Result<PathBuf> {
    let part = dir.join("ffmpeg.part");
    let mut found = false;
    captare_tools::archive::read(archive, &mut |name, data| {
        let to = match name.split_once('/').map(|(_, rest)| rest) {
            Some(rest) if rest.strip_prefix("bin/") == Some(PROGRAM) => {
                found = true;
                part.clone()
            }
            Some("LICENSE" | "LICENSE.txt") => dir.join("FFmpeg-LICENSE.txt"),
            Some("README.txt") => dir.join("FFmpeg-README.txt"),
            _ => return Ok(true),
        };
        let mut f = std::fs::File::create(&to).with_context(|| format!("creating {}", to.display()))?;
        std::io::copy(data, &mut f).with_context(|| format!("writing {}", to.display()))?;
        f.sync_all()?;
        Ok(true)
    })?;
    if !found {
        bail!("no {PROGRAM} in {}", archive.display());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&part, std::fs::Permissions::from_mode(0o755))?;
    }
    let exe = dir.join(PROGRAM);
    std::fs::rename(&part, &exe).with_context(|| format!("creating {}", exe.display()))?;
    Ok(exe)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn the_installers_bring_the_same_build() {
        let script = include_str!("../../../packaging/windows/fetch-ffmpeg.ps1");
        let b = BUILD.unwrap();
        assert!(script.contains(&format!("$version = '{}'", b.version)));
        assert!(script.contains(&format!("$sha256 = '{}'", b.sha256)));
    }

    #[test]
    fn only_the_program_and_its_licence_are_unpacked() {
        use captare_core::config::ArchiveFormat;
        use captare_tools::archive::{Group, Lock, Member, Options, make};
        let t = tempfile::tempdir().unwrap();
        let file = t.path().join("some");
        std::fs::write(&file, b"MZ test").unwrap();
        let pack = |names: &[&str]| {
            let members = names.iter().map(|n| Member { path: file.clone(), name: n.to_string(), size: 7, modified: std::fs::metadata(&file).unwrap().modified().unwrap() }).collect();
            let group = Group { dir: t.path().to_path_buf(), stem: format!("z{}", names.len()), members, folder: None };
            let opts = Options { format: if cfg!(windows) { ArchiveFormat::Zip } else { ArchiveFormat::TarXz }, level: Default::default(), lock: Lock::None };
            make(&group, &opts, &Default::default()).unwrap().path
        };
        let to = t.path().join("to");
        std::fs::create_dir(&to).unwrap();
        assert!(unpack(&pack(&["b/LICENSE"]), &to).is_err());
        let exe = unpack(&pack(&[&format!("b/bin/{PROGRAM}"), "b/bin/ffplay.exe", "b/LICENSE", "b/README.txt"]), &to).unwrap();
        assert_eq!(std::fs::read(&exe).unwrap(), b"MZ test");
        assert!(captare_core::programs::is_executable(&exe));
        assert_eq!(std::fs::read_dir(&to).unwrap().count(), 3);
    }

    /// The real download (about 100 MB): CI runs it with `--ignored`.
    #[test]
    #[ignore = "downloads about 100 MB"]
    fn downloads_a_working_ffmpeg() {
        let dir = tempfile::tempdir().unwrap();
        let build = BUILD.unwrap();
        let exe = fetch_into(&build, &dir.path().join("ffmpeg"), &Default::default()).unwrap();
        let out = std::process::Command::new(&exe).arg("-version").output().unwrap();
        assert!(String::from_utf8_lossy(&out.stdout).starts_with(&format!("ffmpeg version {}", build.version)), "{out:?}");
        let mut left: Vec<_> = std::fs::read_dir(exe.parent().unwrap()).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
        left.sort();
        let expected: &[&str] = if cfg!(windows) { &["FFmpeg-LICENSE.txt", "FFmpeg-README.txt", "ffmpeg.exe"] } else { &["FFmpeg-LICENSE.txt", "ffmpeg"] };
        assert_eq!(left, expected);
    }
}
