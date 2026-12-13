//! Captare's own copy of FFmpeg.
//!
//! Every package brings it along, and it is used before any other ffmpeg on the system (see
//! [`captare_core::programs::ffmpeg`]). Where it is missing (a copy of the program alone, a
//! build from source, a deleted file), the first recording, preview or video tool that needs
//! it fetches the same build into Captare's data folder and goes on. The builds and their
//! SHA-256 are built in: any other file is refused.
//!
//! The update check ([`crate::updater`]) also looks for a newer FFmpeg release from the same
//! projects and installs it without asking. Such
//! a release can't be built in: its SHA-256 is the one GitHub gives for the file, and it must
//! run and encode a short video before it replaces the old copy.

use std::borrow::Cow;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use anyhow::{Context as _, Result, bail};
use captare_core::config::UploadSettings;
use captare_core::programs;
use captare_core::version::is_newer;
use futures::StreamExt as _;
use futures::channel::mpsc;
use gpui::{App, AppContext as _};

use crate::i18n::tr;
use crate::state::AppState;
use crate::updater::GhRelease;

/// A build to download.
#[derive(Debug, Clone, PartialEq)]
struct Build {
    /// What `ffmpeg -version` starts with.
    version: Cow<'static, str>,
    /// The address without the file name.
    url: Cow<'static, str>,
    file: Cow<'static, str>,
    sha256: Cow<'static, str>,
}

/// The build in the packages (packaging/windows/fetch-ffmpeg.ps1 names the same).
#[cfg(windows)]
const BUILD: Option<Build> = Some(Build {
    version: Cow::Borrowed(programs::BUNDLED_FFMPEG),
    url: Cow::Borrowed("https://github.com/GyanD/codexffmpeg/releases/download/9.1"),
    file: Cow::Borrowed("ffmpeg-9.1-essentials_build.zip"),
    sha256: Cow::Borrowed("b9bbbb3acece000cbeec994f856649354e52c773807841e78908374b24d658fd"),
});
/// FFmpeg-Builds keeps the last build of each month for two years: to update, take a newer one of
/// those, with the SHA-256 its release page shows (scripts/fetch-ffmpeg.sh names the same).
/// Needs glibc 2.28, less than Captare.
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
const BUILD: Option<Build> = Some(Build {
    version: Cow::Borrowed("n9.1"),
    url: Cow::Borrowed("https://github.com/FFmpeg-Builds/FFmpeg-Builds/releases/download/autobuild-2026-11-30-12-45"),
    file: Cow::Borrowed("ffmpeg-n9.1-7-gb19b76de55-linux64-gpl-9.1.tar.xz"),
    sha256: Cow::Borrowed("1baa4ab43583a6c9882e7c7e61ed3bf16f8f09254c9a4265d616c30fe1fdf173"),
});
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
const BUILD: Option<Build> = Some(Build {
    version: Cow::Borrowed("n9.1"),
    url: Cow::Borrowed("https://github.com/FFmpeg-Builds/FFmpeg-Builds/releases/download/autobuild-2026-11-30-12-45"),
    file: Cow::Borrowed("ffmpeg-n9.1-7-gb19b76de55-linuxarm64-gpl-9.1.tar.xz"),
    sha256: Cow::Borrowed("4d1269102e02fc809d6564c8c914b955e8210c7cda4a0ae6abaa8601a6388c0f"),
});
#[cfg(not(any(windows, all(target_os = "linux", any(target_arch = "x86_64", target_arch = "aarch64")))))]
const BUILD: Option<Build> = None;

/// Where newer builds are published: GyanD/codexffmpeg and FFmpeg-Builds/FFmpeg-Builds (which
/// was BtbN's), by GitHub's number for the repository. It stays the same when a project moves,
/// and nobody gets it by registering a name that became free. FFmpeg-Builds publishes every
/// day, so its newest few releases do; Gyan's list also has builds of the development version
/// in between.
#[cfg(windows)]
const RELEASES_API: &str = "https://api.github.com/repositories/306803927/releases?per_page=30";
#[cfg(not(windows))]
const RELEASES_API: &str = "https://api.github.com/repositories/292087234/releases?per_page=3";
/// What the tags of usable releases start with. FFmpeg-Builds' release "latest" is left out:
/// its files are replaced every day.
const TAG_PREFIX: &str = if cfg!(windows) { "" } else { "autobuild-" };

const PROGRAM: &str = if cfg!(windows) { "ffmpeg.exe" } else { "ffmpeg" };

enum Progress {
    Started,
    Done,
}

static PROGRESS: OnceLock<mpsc::UnboundedSender<Progress>> = OnceLock::new();

/// From now on a missing ffmpeg is downloaded when something needs it.
pub fn register() {
    if BUILD.is_some() {
        programs::on_missing_ffmpeg(|| fetch().map_err(|e| format!("{e:#}")));
    }
}

/// Say so when a download starts and ends (the app; commands only log it). Also removes a
/// download that is no longer used.
pub fn announce(cx: &mut App) {
    cx.background_spawn(async { remove_unused() }).detach();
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

/// The release version in a build's file name (`9.1`, or `n9.1` in FFmpeg-Builds'), for this system's
/// files only. Builds of the development version have none.
fn version_in(file: &str) -> Option<&str> {
    let v = if cfg!(windows) {
        file.strip_prefix("ffmpeg-")?.strip_suffix("-essentials_build.zip")?
    } else {
        // ffmpeg-n9.1-7-gb19b76de55-linux64-gpl-9.1.tar.xz
        let arch = if cfg!(target_arch = "aarch64") { "-linuxarm64-gpl-" } else { "-linux64-gpl-" };
        let (build, rest) = file.strip_prefix("ffmpeg-")?.split_once(arch)?;
        if !rest.strip_suffix(".tar.xz")?.starts_with(|c: char| c.is_ascii_digit()) {
            return None;
        }
        build.split('-').next().filter(|v| v.starts_with('n'))?
    };
    let number = v.strip_prefix('n').unwrap_or(v);
    (number.contains('.') && number.split('.').all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))).then_some(v)
}

/// The newest FFmpeg release among `releases` (newest first) with a file for this system.
fn newest(releases: &[GhRelease]) -> Option<Build> {
    let mut best: Option<Build> = None;
    let usable = releases.iter().filter(|r| r.tag_name.starts_with(TAG_PREFIX));
    for (r, a) in usable.flat_map(|r| r.assets.iter().map(move |a| (r, a))) {
        let Some(version) = version_in(&a.name) else { continue };
        let Some(sha256) = a.digest.as_deref().and_then(|d| d.strip_prefix("sha256:")).filter(|h| h.len() == 64 && h.bytes().all(|b| b.is_ascii_hexdigit())) else { continue };
        let Some(url) = a.browser_download_url.strip_suffix(&format!("/{}", a.name)).filter(|u| u.starts_with("https://github.com/") && u.ends_with(&format!("/releases/download/{}", r.tag_name))) else { continue };
        if best.as_ref().is_none_or(|b| is_newer(version, &b.version)) {
            best = Some(Build { version: version.to_string().into(), url: url.to_string().into(), file: a.name.clone().into(), sha256: sha256.to_string().into() });
        }
    }
    best
}

/// With every check for a new Captare: install a newer FFmpeg release.
pub fn check_for_update(manual: bool, cx: &mut App) {
    if BUILD.is_none() {
        return;
    }
    let settings = AppState::config(cx).upload.clone();
    cx.spawn(async move |cx| {
        let done = cx.background_spawn(async move { update(manual, &settings) }).await;
        cx.update(|cx| match done {
            Ok(Some(v)) => crate::pipeline::notify_text(trf!("FFmpeg was updated to {version}", version = v.trim_start_matches('n')), "", cx),
            Ok(None) => {}
            Err(e) if manual => crate::pipeline::error(tr("Cannot update FFmpeg"), &e, cx),
            Err(e) => log::warn!("updating FFmpeg failed: {e:#}"),
        });
    })
    .detach();
}

/// Held while the download folder is changed: one at a time, in this process and among the app
/// and `captare` commands.
struct One {
    _file: Option<std::fs::File>,
    _here: std::sync::MutexGuard<'static, ()>,
}

fn one_at_a_time() -> One {
    static ONE: Mutex<()> = Mutex::new(());
    let here = ONE.lock().unwrap_or_else(|e| e.into_inner());
    let path = captare_core::paths::data_dir().join("ffmpeg.lock");
    let file = lock(&path).inspect_err(|e| log::warn!("cannot lock {}: {e:#}", path.display())).ok();
    One { _file: file, _here: here }
}

/// Wait until no other process has `path` locked, then lock it.
fn lock(path: &Path) -> Result<std::fs::File> {
    if let Some(dir) = path.parent() {
        captare_core::fsutil::ensure_private_dir(dir)?;
    }
    let f = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(path)?;
    f.lock()?;
    Ok(f)
}

/// Remove a downloaded FFmpeg once the installed Captare brings one that is as new.
fn remove_unused() {
    if programs::unused_download().is_none() {
        return;
    }
    let _one = one_at_a_time();
    // Looked for again: another process may have put a newer one there.
    if let Some(exe) = programs::unused_download() {
        match remove_download(&exe) {
            Ok(()) => log::info!("removed the downloaded FFmpeg: the installed one is as new"),
            // In use: at the next start.
            Err(e) => log::info!("the downloaded FFmpeg is no longer used but can't be removed yet: {e}"),
        }
    }
}

fn remove_download(exe: &Path) -> std::io::Result<()> {
    std::fs::remove_file(exe)?;
    for f in [programs::FFMPEG_VERSION_FILE, "FFmpeg-LICENSE.txt", "FFmpeg-README.txt", "ffmpeg.old"] {
        let _ = std::fs::remove_file(exe.with_file_name(f));
    }
    Ok(())
}

/// Install a newer FFmpeg release; its version, or `None` when there is nothing to do.
fn update(manual: bool, settings: &UploadSettings) -> Result<Option<String>> {
    let _one = one_at_a_time();
    let Some(have) = programs::own_ffmpeg_version() else {
        log::debug!("no check for a newer FFmpeg: Captare has no copy of its own yet");
        return Ok(None);
    };
    let releases: Vec<GhRelease> = crate::updater::github(settings, RELEASES_API).context("looking for a newer FFmpeg")?;
    let newest = newest(&releases);
    log::debug!("FFmpeg {have} is installed; newest of {} releases: {}", releases.len(), newest.as_ref().map_or("none for this system", |b| &b.file));
    let Some(build) = newest.filter(|b| is_newer(&b.version, &have)) else {
        log::info!("update check: FFmpeg {have} is up to date");
        return Ok(None);
    };
    if !manual && crate::updater::ffmpeg_failed_lately(&build.version) {
        log::info!("FFmpeg {} is not tried again yet: installing it failed less than a day ago", build.version);
        return Ok(None);
    }
    log::info!("updating FFmpeg {have} to {}", build.file);
    if let Err(e) = fetch_into(&build, &programs::downloads_dir(), settings) {
        crate::updater::note_ffmpeg_failed(&build.version);
        return Err(e);
    }
    log::info!("FFmpeg was updated to {}", build.version);
    Ok(Some(build.version.into_owned()))
}

/// Download ffmpeg into [`programs::downloads_dir`]. Blocks; a second caller waits for the
/// first one's download.
fn fetch() -> Result<PathBuf> {
    let _one = one_at_a_time();
    if let Some(p) = programs::own_ffmpeg() {
        return Ok(p);
    }
    let build = BUILD.context("there is no FFmpeg to download for this system")?;
    log::info!("FFmpeg is missing: downloading {}", build.file);
    tell(Progress::Started);
    let settings = captare_core::Config::load_strict().map(|c| c.upload).unwrap_or_else(|e| {
        log::info!("downloading FFmpeg without the proxy settings, the settings can't be read: {e:#}");
        Default::default()
    });
    let exe = fetch_into(&build, &programs::downloads_dir(), &settings).context("FFmpeg is missing and could not be downloaded")?;
    log::info!("FFmpeg {} is in {}", build.version, exe.display());
    tell(Progress::Done);
    Ok(exe)
}

/// Download `build`, try it, and only then put it in `dir` (in place of an older one).
fn fetch_into(build: &Build, dir: &Path, settings: &UploadSettings) -> Result<PathBuf> {
    let new = dir.join("new");
    // Left over when Captare was closed during a download.
    let _ = std::fs::remove_dir_all(&new);
    std::fs::create_dir_all(&new).with_context(|| format!("creating {}", new.display()))?;
    let r = (|| {
        let archive = new.join(&*build.file);
        let agent = crate::updater::agent(settings, Duration::from_secs(30 * 60))?;
        crate::updater::download(&agent, &build.file, &format!("{}/{}", build.url, build.file), &build.sha256, &archive)?;
        let t = std::time::Instant::now();
        let exe = unpack(&archive, &new)?;
        log::debug!("FFmpeg unpacked in {} ms", crate::trail::ms(t));
        std::fs::remove_file(&archive)?;
        let t = std::time::Instant::now();
        try_out(&exe, &build.version)?;
        log::debug!("the new FFmpeg runs and encodes video ({} ms)", crate::trail::ms(t));
        put_in_place(&new, dir, &build.version)
    })();
    let _ = std::fs::remove_dir_all(&new);
    r
}

/// The new program must start, be the expected version and encode a short video.
fn try_out(exe: &Path, version: &str) -> Result<()> {
    let run = |args: &[&str]| {
        let mut c = captare_tools::proc::minimal_command(exe);
        c.args(args);
        captare_tools::proc::run(c, None, Duration::from_secs(60), None, None).context("the downloaded FFmpeg doesn't run")
    };
    let out = run(&["-version"])?;
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    // "9.1-essentials_build-www.gyan.dev", "n9.1-7-gb19b76de55-20261130"
    let is_it = text.strip_prefix("ffmpeg version ").and_then(|t| t.strip_prefix(version)).is_some_and(|rest| rest.starts_with(['-', ' ']));
    if !is_it {
        bail!("the downloaded FFmpeg is not version {version}: {}", text.lines().next().unwrap_or_default());
    }
    let out = run(&["-hide_banner", "-loglevel", "error", "-f", "lavfi", "-i", "testsrc=size=64x64:rate=10:duration=0.5", "-c:v", "libx264", "-pix_fmt", "yuv420p", "-f", "null", "-"])?;
    if !out.status.success() {
        bail!("the downloaded FFmpeg can't encode video: {}", out.stderr_tail());
    }
    Ok(())
}

/// Move the files in `new` to `dir`, the program last but for the note of its version.
fn put_in_place(new: &Path, dir: &Path, version: &str) -> Result<PathBuf> {
    for f in ["FFmpeg-LICENSE.txt", "FFmpeg-README.txt"] {
        if new.join(f).is_file() {
            std::fs::rename(new.join(f), dir.join(f)).with_context(|| format!("replacing {f}"))?;
        }
    }
    let (from, exe) = (new.join(PROGRAM), dir.join(PROGRAM));
    let old = dir.join("ffmpeg.old");
    let _ = std::fs::remove_file(&old);
    // A program just unpacked can be held for a moment (a virus scan): wait for it.
    if let Err(e) = rename_soon(&from, &exe) {
        // With no copy there yet (the first download) there is nothing to move away.
        if !exe.exists() {
            return Err(e).with_context(|| format!("putting {} in place", exe.display()));
        }
        log::debug!("{} can't be replaced directly ({e}); moving the old one away first", exe.display());
        // Windows doesn't replace a running program (a recording), but renames it.
        rename_soon(&exe, &old).with_context(|| format!("replacing {}", exe.display()))?;
        if let Err(e) = rename_soon(&from, &exe) {
            let _ = std::fs::rename(&old, &exe);
            return Err(e).with_context(|| format!("replacing {}", exe.display()));
        }
        let _ = std::fs::remove_file(&old);
    }
    let note = dir.join(programs::FFMPEG_VERSION_FILE);
    std::fs::write(&note, version).with_context(|| format!("writing {}", note.display()))?;
    Ok(exe)
}

/// Rename, trying again for a moment: a program that is just starting, or that a virus
/// scanner is reading, can't be renamed for a short while (Windows: "being used by another
/// process").
fn rename_soon(from: &Path, to: &Path) -> std::io::Result<()> {
    let mut tries = 0;
    loop {
        match std::fs::rename(from, to) {
            Err(e) if tries < 20 && from.exists() => {
                tries += 1;
                log::debug!("{} can't be renamed yet ({e}); trying again", from.display());
                std::thread::sleep(Duration::from_millis(100));
            }
            r => return r,
        }
    }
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

    #[cfg(target_os = "linux")]
    #[test]
    fn the_packages_bring_the_same_build() {
        let script = include_str!("../../../scripts/fetch-ffmpeg.sh");
        let b = BUILD.unwrap();
        for part in [&b.url, &b.file, &b.sha256] {
            assert!(script.contains(&**part), "{part}");
        }
        assert_eq!(b.version.trim_start_matches('n'), programs::BUNDLED_FFMPEG);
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

    fn release(tag: &str, files: &[&str]) -> GhRelease {
        let base = "https://github.com/some/project/releases/download/";
        let assets: Vec<_> = files.iter().map(|f| serde_json::json!({"name": f, "browser_download_url": format!("{base}{tag}/{f}"), "digest": format!("sha256:{}", "a".repeat(64))})).collect();
        serde_json::from_value(serde_json::json!({"tag_name": tag, "html_url": "", "assets": assets})).unwrap()
    }

    #[test]
    fn the_newest_release_is_found_among_other_builds() {
        let (a, b) = if cfg!(windows) {
            (
                release("2027-01-03-git-979c397ce7", &["ffmpeg-2027-01-03-git-979c397ce7-essentials_build.zip"]),
                release("9.1.1", &["ffmpeg-9.1.1-essentials_build.7z", "ffmpeg-9.1.1-essentials_build.zip", "ffmpeg-9.1.1-full_build.zip"]),
            )
        } else {
            let arch = if cfg!(target_arch = "aarch64") { "linuxarm64" } else { "linux64" };
            let names = [
                format!("ffmpeg-N-129609-g8538c65284-{arch}-gpl.tar.xz"),
                format!("ffmpeg-n8.1.4-4-g49be4137df-{arch}-gpl-8.1.tar.xz"),
                format!("ffmpeg-n9.1.1-2-g79619c55e3-{arch}-gpl-shared-9.1.tar.xz"),
                format!("ffmpeg-n9.1.1-2-g79619c55e3-{arch}-gpl-9.1.tar.xz"),
                "ffmpeg-n9.9-win64-gpl-9.9.zip".to_string(),
            ];
            (release("latest", &[&format!("ffmpeg-n9.9-latest-{arch}-gpl-9.9.tar.xz")]), release("autobuild-2027-01-03-12-40", &names.each_ref().map(|n| n.as_str())))
        };
        let found = newest(&[a.clone(), b.clone()]).unwrap();
        assert_eq!(found.version.trim_start_matches('n'), "9.1.1");
        assert_eq!(version_in(&found.file), Some(&*found.version));
        assert!(is_newer(&found.version, "n9.1-7-gb19b76de55"));
        assert_eq!(newest(&[a]), None);
        // Without a checksum, or from somewhere else: not taken.
        let mut bad = b.clone();
        bad.assets.iter_mut().for_each(|a| a.digest = None);
        assert_eq!(newest(&[bad]), None);
        let mut bad = b;
        bad.assets.iter_mut().for_each(|a| a.browser_download_url = format!("https://example.com/{}", a.name));
        assert_eq!(newest(&[bad]), None);
        // The built-in build is named like the ones looked for.
        assert_eq!(version_in(&BUILD.unwrap().file).map(str::to_string), Some(BUILD.unwrap().version.into_owned()));
    }

    #[test]
    fn a_second_process_waits_for_the_first_ones_download() {
        let t = tempfile::tempdir().unwrap();
        let path = t.path().join("data").join("ffmpeg.lock");
        let first = lock(&path).unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::scope(|s| {
            s.spawn(|| {
                // A lock belongs to the open file, as it does in another process.
                let _second = lock(&path).unwrap();
                tx.send(()).unwrap();
            });
            assert!(rx.recv_timeout(Duration::from_millis(300)).is_err());
            drop(first);
            rx.recv_timeout(Duration::from_secs(20)).unwrap();
        });
    }

    #[test]
    fn an_unused_download_goes_with_its_notes() {
        let t = tempfile::tempdir().unwrap();
        for f in [PROGRAM, programs::FFMPEG_VERSION_FILE, "FFmpeg-LICENSE.txt", "mine.txt"] {
            std::fs::write(t.path().join(f), b"x").unwrap();
        }
        remove_download(&t.path().join(PROGRAM)).unwrap();
        assert_eq!(std::fs::read_dir(t.path()).unwrap().count(), 1);
        assert!(t.path().join("mine.txt").exists());
    }

    #[test]
    fn a_new_version_replaces_the_old_one_even_while_it_runs() {
        let t = tempfile::tempdir().unwrap();
        let (dir, exe) = (t.path(), t.path().join(PROGRAM));
        // Some program that keeps running: this test's own.
        std::fs::copy(std::env::current_exe().unwrap(), &exe).unwrap();
        let mut running = std::process::Command::new(&exe).args(["--ignored", "--exact", "ffmpeg::tests::sleeps"]).stdout(std::process::Stdio::piped()).spawn().unwrap();
        // Replaced once it runs: while Windows (or a virus scanner) is still starting it, it
        // can't be renamed at all.
        let mut first = String::new();
        std::io::BufRead::read_line(&mut std::io::BufReader::new(running.stdout.take().unwrap()), &mut first).unwrap();
        let replace = |v: &str| {
            let new = dir.join("new");
            std::fs::create_dir_all(&new)?;
            std::fs::write(new.join(PROGRAM), v)?;
            put_in_place(&new, dir, v)?;
            anyhow::Ok((std::fs::read_to_string(&exe)?, std::fs::read_to_string(dir.join(programs::FFMPEG_VERSION_FILE))?))
        };
        let done = ["9.2", "9.3"].map(|v| (v, replace(v)));
        let _ = running.kill();
        let _ = running.wait();
        for (v, r) in done {
            assert_eq!(r.unwrap(), (v.to_string(), v.to_string()));
        }
    }

    #[test]
    fn the_first_copy_is_put_in_place_even_while_it_is_held() {
        let t = tempfile::tempdir().unwrap();
        let (dir, new) = (t.path(), t.path().join("new"));
        std::fs::create_dir_all(&new).unwrap();
        std::fs::write(new.join(PROGRAM), "9.1").unwrap();
        // Held without sharing for a moment, as a virus scanner holds a file just unpacked.
        #[cfg(windows)]
        let holder = {
            use std::os::windows::fs::OpenOptionsExt;
            let f = std::fs::OpenOptions::new().read(true).share_mode(0).open(new.join(PROGRAM)).unwrap();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(400));
                drop(f);
            })
        };
        let exe = put_in_place(&new, dir, "9.1").unwrap();
        #[cfg(windows)]
        holder.join().unwrap();
        assert_eq!(std::fs::read_to_string(exe).unwrap(), "9.1");
        assert!(!dir.join("ffmpeg.old").exists());
    }

    #[test]
    #[ignore = "run by a_new_version_replaces_the_old_one_even_while_it_runs"]
    fn sleeps() {
        std::thread::sleep(Duration::from_secs(20));
    }

    /// Asks GitHub; CI runs it with `--ignored`.
    #[test]
    #[ignore = "needs the network"]
    fn finds_the_published_releases() {
        let releases: Vec<GhRelease> = match crate::updater::github(&Default::default(), RELEASES_API) {
            // CI's machines share addresses, and GitHub limits requests per address.
            Err(e) if matches!(e.downcast_ref(), Some(ureq::Error::StatusCode(403 | 429))) => return eprintln!("not checked: {e:#}"),
            r => r.unwrap(),
        };
        let b = newest(&releases).expect("a release for this system");
        assert!(!is_newer(&BUILD.unwrap().version, &b.version), "{b:?}");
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
        let expected: &[&str] = if cfg!(windows) { &["FFmpeg-LICENSE.txt", "FFmpeg-README.txt", "FFmpeg-VERSION.txt", "ffmpeg.exe"] } else { &["FFmpeg-LICENSE.txt", "FFmpeg-VERSION.txt", "ffmpeg"] };
        assert_eq!(left, expected);
    }
}
