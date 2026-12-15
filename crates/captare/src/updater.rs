//! Updates: once a day (when on in Settings) and on "Check Now", ask GitHub for the
//! latest release; when it is newer, offer to download and install it. The same check keeps
//! Captare's own FFmpeg up to date (see [`crate::ffmpeg`]).
//!
//! How it installs depends on how Captare was installed:
//! * AppImage: the new AppImage replaces the running one, then Captare restarts.
//! * Arch, Debian/Ubuntu, Fedora packages: the package manager installs the new package
//!   through `pkexec` (the desktop asks for the password), then Captare restarts.
//! * Windows: the matching installer (.exe or .msi) runs, which starts Captare again.
//! * Flatpak, macOS and builds from source: the release page opens instead.
//!
//! Before anything runs, the release's SHA256SUMS.txt must carry two valid signatures from
//! Captare's release keys, a classical and a post-quantum one: SHA256SUMS.txt.sig
//! (Ed25519) and SHA256SUMS.txt.mldsa.sig (ML-DSA-65, FIPS 204). Both public keys are
//! built in (packaging/update-signing.pub, packaging/update-signing-mldsa.pub), both must
//! verify, so forging an update needs both schemes broken. The download must then match
//! its checksum there, and the files listed there must be of the offered version: an old
//! signed release can't be passed off as a new one. A release published without the keys
//! (a stolen GitHub token, a compromised CI run) is refused, not only a damaged download.

use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context as _, Result, anyhow, bail};
use captare_core::programs;
use captare_core::version::is_newer;
use gpui::{App, AppContext as _, AsyncApp};
use serde::{Deserialize, Serialize};

use crate::i18n::tr;
use crate::state::AppState;

const LATEST_API: &str = "https://api.github.com/repos/LaizUnicorn/captare/releases/latest";
const CHANGELOG_API: &str = "https://api.github.com/repos/LaizUnicorn/captare/contents/CHANGELOG.md";
/// The running version (debug builds: `CAPTARE_TEST_VERSION` overrides it).
pub fn current() -> &'static str {
    static V: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    V.get_or_init(|| crate::debug_hooks::value(crate::debug_hooks::VERSION).unwrap_or_else(|| env!("CARGO_PKG_VERSION").to_string()))
}
/// Largest download accepted (the packages are ~20 MB).
const MAX_DOWNLOAD: u64 = 400 * 1024 * 1024;
/// Captare's release key: SHA256SUMS.txt of every release is signed with its private half
/// (kept out of the repository, a CI secret). Hex, from packaging/update-signing.pub.
const RELEASE_KEY: &str = include_str!("../../../packaging/update-signing.pub");
/// The post-quantum half of the release key (ML-DSA-65), hex; signs the same file.
const RELEASE_KEY_MLDSA: &str = include_str!("../../../packaging/update-signing-mldsa.pub");

// ---------------------------------------------------------------------------------------
// Remembered state (data dir, updates.json)

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
#[serde(default)]
struct UpdateState {
    /// Unix time of the last automatic or manual check.
    last_check: u64,
    /// A version the user chose to skip (automatic checks don't offer it again).
    skipped: String,
    /// The version that ran last: a different one means a new install or an update.
    last_run_version: String,
    /// The newer version the last check found (empty: none), for the tray badge.
    available: String,
    /// The FFmpeg version that could not be installed last, and when.
    ffmpeg_failed: String,
    ffmpeg_failed_at: u64,
}

fn state_file() -> PathBuf {
    captare_core::paths::data_dir().join("updates.json")
}

fn load_state() -> UpdateState {
    let read = || -> Result<UpdateState> { Ok(serde_json::from_slice(&std::fs::read(state_file())?)?) };
    read().unwrap_or_else(|e| {
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| log::log!(if state_file().exists() { crate::trail::level(log::Level::Warn) } else { log::Level::Debug }, "starting without {}: {e:#}", state_file().display()));
        UpdateState::default()
    })
}

fn save_state(s: &UpdateState) {
    let path = state_file();
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    // Whole or not at all: a half-written file would forget the skipped version.
    if let Err(e) = serde_json::to_vec_pretty(s).map_err(anyhow::Error::from).and_then(|b| Ok(captare_core::fsutil::atomic_write(&path, &b, 0o644)?)) {
        log::warn!("cannot save {}: {e:#}", path.display());
    }
}

/// Change the remembered state. One change at a time: the update check, FFmpeg's and the
/// window each change their own field, and none may undo another's.
fn update_state<R>(change: impl FnOnce(&mut UpdateState) -> R) -> R {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _held = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut s = load_state();
    let r = change(&mut s);
    save_state(&s);
    r
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// Whether installing this FFmpeg version failed in the last day: automatic checks, which
/// also run whenever the window opens, don't download it again and again.
pub(crate) fn ffmpeg_failed_lately(version: &str) -> bool {
    let s = load_state();
    s.ffmpeg_failed == version && now().saturating_sub(s.ffmpeg_failed_at) < 24 * 60 * 60
}

pub(crate) fn note_ffmpeg_failed(version: &str) {
    update_state(|s| {
        s.ffmpeg_failed = version.to_string();
        s.ffmpeg_failed_at = now();
    });
}

/// Whether this version hasn't opened its window yet (a new install or an update).
pub fn first_run_of_this_version() -> bool {
    load_state().last_run_version != current()
}

/// The version that ran before this one, when this is the first start after an update
/// (`None` on a new install or when this version has run before).
pub fn updated_from() -> Option<String> {
    let last = load_state().last_run_version;
    (!last.is_empty() && last != current()).then_some(last)
}

/// Record that this version opened its window.
pub fn mark_first_run_done() {
    if load_state().last_run_version == current() {
        return;
    }
    update_state(|s| {
        log::info!("first run of Captare {} (last: {})", current(), if s.last_run_version.is_empty() { "none" } else { &s.last_run_version });
        s.last_run_version = current().to_string();
    });
}

// ---------------------------------------------------------------------------------------
// Schedule

/// `"HH:MM"` (24-hour; also `"H:MM"`, `"HH"`) → minutes after midnight.
pub fn parse_check_time(s: &str) -> Option<u32> {
    let s = s.trim();
    let (h, m) = s.split_once(':').unwrap_or((s, "0"));
    let (h, m): (u32, u32) = (h.trim().parse().ok()?, m.trim().parse().ok()?);
    (h < 24 && m < 60).then_some(h * 60 + m)
}

/// The latest scheduled check time at or before `now` (local time): today at `minutes`
/// after midnight once that has passed, else yesterday's.
fn last_due(now: chrono::DateTime<chrono::Local>, minutes: u32) -> Option<chrono::DateTime<chrono::Local>> {
    use chrono::{Days, NaiveTime, TimeZone as _};
    let at = NaiveTime::from_hms_opt(minutes / 60, minutes % 60, 0)?;
    let today = chrono::Local.from_local_datetime(&now.date_naive().and_time(at)).earliest()?;
    if today <= now { Some(today) } else { chrono::Local.from_local_datetime(&now.date_naive().checked_sub_days(Days::new(1))?.and_time(at)).earliest() }
}

/// Whether the daily check is due: its time today (or yesterday) has passed since the
/// last check. A computer that was off or asleep then checks once it runs again.
fn due(last_check: u64, now: chrono::DateTime<chrono::Local>, minutes: u32) -> bool {
    last_due(now, minutes).is_some_and(|t| (last_check as i64) < t.timestamp())
}

// ---------------------------------------------------------------------------------------
// How Captare was installed

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstallKind {
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    AppImage,
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    Arch,
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    Deb,
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    Rpm,
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    Flatpak,
    #[cfg_attr(not(windows), allow(dead_code))]
    WindowsSetup,
    #[cfg_attr(not(windows), allow(dead_code))]
    WindowsMsi,
    /// macOS, a build from source, or anything else: the release page opens.
    Manual,
}

impl InstallKind {
    /// Whether Captare can install the update itself.
    pub fn installs_itself(self) -> bool {
        !matches!(self, InstallKind::Flatpak | InstallKind::Manual)
    }

    /// The release file for this kind.
    fn matches_asset(self, name: &str) -> bool {
        let n = name.to_ascii_lowercase();
        match self {
            InstallKind::AppImage => n.ends_with(".appimage") && n.contains(std::env::consts::ARCH),
            InstallKind::Arch => n.ends_with(".pkg.tar.zst") && n.contains(std::env::consts::ARCH),
            InstallKind::Deb => n.ends_with(".deb") && n.contains(if cfg!(target_arch = "aarch64") { "arm64" } else { "amd64" }),
            InstallKind::Rpm => n.ends_with(".rpm") && n.contains(std::env::consts::ARCH),
            InstallKind::WindowsSetup => n.ends_with("-setup.exe"),
            InstallKind::WindowsMsi => n.ends_with(".msi"),
            InstallKind::Flatpak | InstallKind::Manual => false,
        }
    }
}

/// How this copy was installed. Found once per run: on Linux it asks the package managers,
/// which takes a moment, and windows ask for it while they draw.
pub fn install_kind() -> InstallKind {
    static KIND: std::sync::OnceLock<InstallKind> = std::sync::OnceLock::new();
    *KIND.get_or_init(|| {
        let exe = programs::current_exe().ok();
        detect_kind(exe.as_deref())
    })
}

#[cfg(target_os = "linux")]
fn detect_kind(exe: Option<&Path>) -> InstallKind {
    if programs::appimage().is_some() {
        return InstallKind::AppImage;
    }
    if Path::new("/.flatpak-info").exists() {
        return InstallKind::Flatpak;
    }
    let Some(exe) = exe.filter(|e| e.starts_with("/usr/")) else { return InstallKind::Manual };
    let owns = |cmd: &str, args: &[&str]| {
        std::process::Command::new(cmd)
            .args(args)
            .arg(exe)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    };
    if owns("pacman", &["-Qqo"]) {
        InstallKind::Arch
    } else if owns("dpkg", &["-S"]) {
        InstallKind::Deb
    } else if owns("rpm", &["-qf"]) {
        InstallKind::Rpm
    } else {
        InstallKind::Manual
    }
}

#[cfg(windows)]
fn detect_kind(exe: Option<&Path>) -> InstallKind {
    let Some(dir) = exe.and_then(Path::parent) else { return InstallKind::Manual };
    // Inno Setup leaves its uninstaller next to the program; the .msi installs into
    // %LOCALAPPDATA%\Programs\Captare without one.
    if dir.join("unins000.exe").is_file() {
        return InstallKind::WindowsSetup;
    }
    let msi_dir = std::env::var_os("LOCALAPPDATA").map(|d| Path::new(&d).join("Programs").join("Captare"));
    if msi_dir.is_some_and(|d| same_dir(&d, dir)) {
        return InstallKind::WindowsMsi;
    }
    InstallKind::Manual
}

#[cfg(windows)]
fn same_dir(a: &Path, b: &Path) -> bool {
    match (a.canonicalize(), b.canonicalize()) {
        (Ok(a), Ok(b)) => a == b,
        _ => a.to_string_lossy().eq_ignore_ascii_case(&b.to_string_lossy()),
    }
}

#[cfg(not(any(target_os = "linux", windows)))]
fn detect_kind(_exe: Option<&Path>) -> InstallKind {
    InstallKind::Manual
}

// ---------------------------------------------------------------------------------------
// GitHub

#[derive(Debug, Clone, Deserialize)]
pub(crate) struct GhAsset {
    pub(crate) name: String,
    pub(crate) browser_download_url: String,
    #[serde(default)]
    size: u64,
}

#[derive(Debug, Clone, Deserialize)]
pub(crate) struct GhRelease {
    pub(crate) tag_name: String,
    html_url: String,
    #[serde(default)]
    body: Option<String>,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    pub(crate) assets: Vec<GhAsset>,
}

#[derive(Debug, Clone)]
pub struct Release {
    pub version: String,
    pub page: String,
    pub notes: String,
    assets: Vec<GhAsset>,
}

pub(crate) fn agent(settings: &captare_core::config::UploadSettings, timeout: Duration) -> Result<ureq::Agent> {
    // The user's proxy applies here too, like every other request.
    let proxy = match settings.proxy.as_deref().map(str::trim).filter(|p| !p.is_empty()) {
        Some(p) => Some(ureq::Proxy::new(p).map_err(|e| anyhow!("invalid proxy: {e}"))?),
        None => None,
    };
    Ok(ureq::Agent::config_builder()
        .timeout_global(Some(timeout))
        .timeout_connect(Some(Duration::from_secs(20)))
        .https_only(true)
        .proxy(proxy)
        .user_agent(captare_upload::http::USER_AGENT)
        .tls_config(captare_upload::http::tls_config())
        .build()
        .into())
}

/// Ask GitHub's API.
pub(crate) fn github<T: serde::de::DeserializeOwned>(settings: &captare_core::config::UploadSettings, url: &str) -> Result<T> {
    let t = std::time::Instant::now();
    let r = agent(settings, Duration::from_secs(30))?
        .get(url)
        .header("Accept", "application/vnd.github+json")
        .call()
        .context("asking GitHub for the latest release")?
        .body_mut()
        .read_json()
        .context("reading GitHub's answer")?;
    log::debug!("{} answered in {} ms", url.split('?').next().unwrap_or_default(), crate::trail::ms(t));
    Ok(r)
}

/// The latest published release.
fn fetch_latest(settings: &captare_core::config::UploadSettings) -> Result<Release> {
    let rel: GhRelease = github(settings, LATEST_API)?;
    log::debug!("latest release: {} with {} files: {}", rel.tag_name, rel.assets.len(), rel.assets.iter().map(|a| a.name.as_str()).collect::<Vec<_>>().join(", "));
    if rel.draft || rel.prerelease {
        bail!("the latest release is not final");
    }
    Ok(Release {
        version: rel.tag_name.trim_start_matches(['v', 'V']).to_string(),
        page: rel.html_url,
        notes: rel.body.unwrap_or_default(),
        assets: rel.assets,
    })
}

/// What the update to `version` changes: every version after the running one, from the
/// changelog as released, else the release page's own `notes`.
fn changes(version: &str, notes: &str, settings: &captare_core::config::UploadSettings) -> Vec<crate::changelog::Version> {
    let list = match fetch_changelog(version, settings) {
        Ok(text) => crate::changelog::between(crate::changelog::parse(&text), current(), version),
        Err(e) => {
            log::info!("no changelog for {version}: {e:#}");
            Vec::new()
        }
    };
    if list.is_empty() { crate::changelog::from_notes(version, notes).into_iter().collect() } else { list }
}

fn fetch_changelog(version: &str, settings: &captare_core::config::UploadSettings) -> Result<String> {
    if let Some(file) = crate::debug_hooks::value(crate::debug_hooks::CHANGELOG) {
        return Ok(std::fs::read_to_string(file)?);
    }
    if !version.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-')) {
        bail!("unexpected version {version:?}");
    }
    // The update window waits for this: give up soon.
    agent(settings, Duration::from_secs(10))?
        .get(format!("{CHANGELOG_API}?ref=v{version}"))
        .header("Accept", "application/vnd.github.raw+json")
        .call()
        .context("downloading the changelog")?
        .body_mut()
        .with_config()
        .limit(512 * 1024)
        .read_to_string()
        .context("reading the changelog")
}

/// Download `url` (called `name` in errors) into `dest`, checking its SHA-256.
pub(crate) fn download(agent: &ureq::Agent, name: &str, url: &str, sha256: &str, dest: &Path) -> Result<()> {
    use sha2::{Digest, Sha256};
    let t = std::time::Instant::now();
    log::debug!("downloading {name} to {}", dest.display());
    let mut resp = agent.get(url).call().with_context(|| format!("downloading {name}"))?;
    let mut reader = resp.body_mut().with_config().limit(MAX_DOWNLOAD).reader();
    // A fresh file: never written through an existing file or a link put in its place.
    let _ = std::fs::remove_file(dest);
    let mut file = std::fs::OpenOptions::new().write(true).create_new(true).open(dest).with_context(|| format!("creating {}", dest.display()))?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 64 * 1024];
    let mut size = 0;
    let written = (|| -> Result<()> {
        loop {
            let n = reader.read(&mut buf).with_context(|| format!("downloading {name}"))?;
            if n == 0 {
                break;
            }
            size += n;
            hasher.update(&buf[..n]);
            std::io::Write::write_all(&mut file, &buf[..n])?;
        }
        Ok(file.sync_all()?)
    })();
    if let Err(e) = written {
        // A broken-off download isn't left behind (an AppImage's sits beside it).
        drop(file);
        let _ = std::fs::remove_file(dest);
        return Err(e);
    }
    let got: String = hasher.finalize().iter().map(|b| format!("{b:02x}")).collect();
    let matches = got.eq_ignore_ascii_case(sha256);
    log::info!("downloaded {name}: {size} bytes in {} ms, SHA-256 {got} {}", crate::trail::ms(t), if matches { "as expected".to_string() } else { format!("instead of {sha256}") });
    if !matches {
        let _ = std::fs::remove_file(dest);
        bail!("{name} doesn't match its checksum; nothing was installed");
    }
    Ok(())
}

/// The release's SHA256SUMS.txt, once both its signatures (Ed25519 and ML-DSA-65) are
/// found to be the release keys'.
fn signed_sums(rel: &Release, agent: &ureq::Agent) -> Result<String> {
    let named = |n: &str| rel.assets.iter().find(|a| a.name.eq_ignore_ascii_case(n)).ok_or_else(|| anyhow!("the release has no {n}"));
    let (sums_asset, sig_asset) = (named("SHA256SUMS.txt")?, named("SHA256SUMS.txt.sig").context("it isn't signed; nothing was installed")?);
    let pq_asset = named("SHA256SUMS.txt.mldsa.sig").context("it has no post-quantum signature; nothing was installed")?;
    let sums = agent.get(&sums_asset.browser_download_url).call().context("downloading SHA256SUMS.txt")?.body_mut().with_config().limit(64 * 1024).read_to_string()?;
    let sig = agent.get(&sig_asset.browser_download_url).call().context("downloading SHA256SUMS.txt.sig")?.body_mut().with_config().limit(1024).read_to_string()?;
    let pq_sig = agent.get(&pq_asset.browser_download_url).call().context("downloading SHA256SUMS.txt.mldsa.sig")?.body_mut().with_config().limit(16 * 1024).read_to_string()?;
    verify_signature(sums.as_bytes(), &sig, &pq_sig)?;
    Ok(sums)
}

/// The FFmpeg builds release `rel` trusts: its verified SHA256SUMS.txt and its small
/// `ffmpeg.json` (checked against that list by [`crate::ffmpeg`]). `None` when the release
/// names none (releases before FFmpeg was pinned this way).
pub(crate) fn ffmpeg_pins(rel: &Release, settings: &captare_core::config::UploadSettings) -> Result<Option<(String, Vec<u8>)>> {
    let Some(list) = rel.assets.iter().find(|a| a.name == "ffmpeg.json") else { return Ok(None) };
    let agent = agent(settings, Duration::from_secs(60))?;
    let sums = signed_sums(rel, &agent)?;
    let json = agent.get(&list.browser_download_url).call().context("downloading ffmpeg.json")?.body_mut().with_config().limit(64 * 1024).read_to_vec()?;
    Ok(Some((sums, json)))
}

/// Whether `sig_hex` is the release key's signature of `sums`.
fn verify_signature(sums: &[u8], sig_hex: &str, mldsa_hex: &str) -> Result<()> {
    use ed25519_dalek::{Signature, VerifyingKey};
    let unsigned = || anyhow!("the release isn't signed with Captare's release keys; nothing was installed");
    let key: [u8; 32] = hex::decode(RELEASE_KEY.trim()).ok().and_then(|k| k.try_into().ok()).ok_or_else(|| anyhow!("bad built-in release key"))?;
    let key = VerifyingKey::from_bytes(&key).map_err(|_| anyhow!("bad built-in release key"))?;
    let sig: [u8; 64] = hex::decode(sig_hex.trim()).ok().and_then(|s| s.try_into().ok()).ok_or_else(|| anyhow!("SHA256SUMS.txt.sig is not a signature"))?;
    let checked = |name: &str, ok: bool| log::info!("SHA256SUMS.txt: the {name} signature is {}", if ok { "good" } else { "wrong" });
    let classic = key.verify_strict(sums, &Signature::from_bytes(&sig));
    checked("Ed25519", classic.is_ok());
    classic.map_err(|_| unsigned())?;
    // Post-quantum: ML-DSA-65 over the same bytes, also required.
    use aws_lc_rs::signature::{ML_DSA_65, UnparsedPublicKey};
    let pq_key = hex::decode(RELEASE_KEY_MLDSA.trim()).map_err(|_| anyhow!("bad built-in release key"))?;
    let pq_sig = hex::decode(mldsa_hex.trim()).map_err(|_| anyhow!("SHA256SUMS.txt.mldsa.sig is not a signature"))?;
    let pq = UnparsedPublicKey::new(&ML_DSA_65, pq_key).verify(sums, &pq_sig);
    checked("ML-DSA-65", pq.is_ok());
    pq.map_err(|_| unsigned())
}

/// SHA-256 of a file, as lowercase hex.
fn file_sha256(f: &mut std::fs::File) -> Result<String> {
    use sha2::{Digest, Sha256};
    use std::io::Seek as _;
    f.seek(std::io::SeekFrom::Start(0))?;
    let mut hasher = Sha256::new();
    std::io::copy(f, &mut hasher)?;
    Ok(hasher.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

/// The SHA-256 of `name` in a SHA256SUMS file (`<hash>  <name>` lines).
pub(crate) fn checksum_for(sums: &str, name: &str) -> Option<String> {
    sums.lines().find_map(|l| {
        let (hash, file) = l.trim().split_once(char::is_whitespace)?;
        let file = file.trim().trim_start_matches('*');
        (file == name && hash.len() == 64 && hash.chars().all(|c| c.is_ascii_hexdigit())).then(|| hash.to_ascii_lowercase())
    })
}

/// The version in the name of a package: `captare-0.1.2-1-x86_64.pkg.tar.zst`. The AppImage's
/// and the Flatpak's have none.
fn version_in(file: &str) -> Option<&str> {
    let rest = file.get(.."captare-".len()).filter(|s| s.eq_ignore_ascii_case("captare-") || s.eq_ignore_ascii_case("captare_")).and_then(|s| file.strip_prefix(s))?;
    let v = rest.split(|c: char| !(c.is_ascii_digit() || c == '.')).next()?;
    (v.contains('.') && v.starts_with(|c: char| c.is_ascii_digit())).then_some(v)
}

/// The signed list `sums` must be of release `version`, whose `file` is to be installed: by the
/// file's own name, or when that has no version by the names of the others.
fn check_version(sums: &str, file: &str, version: &str) -> Result<()> {
    let same = |v: &str| version.split(['-', '+']).next() == Some(v);
    let ok = match version_in(file) {
        Some(v) => same(v),
        None => sums.lines().filter_map(|l| l.split_whitespace().nth(1)).any(|n| version_in(n.trim_start_matches('*')).is_some_and(same)),
    };
    if !ok {
        bail!("the release's files are not those of version {version}; nothing was installed");
    }
    Ok(())
}

// ---------------------------------------------------------------------------------------
// Checking

/// Start the daily check (it does nothing while turned off in Settings), and show the
/// badge for an update an earlier check found.
pub fn start(cx: &mut App) {
    let state = load_state();
    let available = state.available;
    log::debug!(
        "updates: last check {}, known newer version {}, skipped version {}",
        chrono::DateTime::from_timestamp(state.last_check as i64, 0).filter(|_| state.last_check > 0).map_or("never".to_string(), |t| t.to_rfc3339()),
        if available.is_empty() { "none" } else { &available },
        if state.skipped.is_empty() { "none" } else { &state.skipped }
    );
    // Not for a version the user chose to skip, as after a check.
    set_available(is_newer(&available, current()) && available != state.skipped, cx);
    cx.spawn(async move |cx| {
        // Let the app settle (and the network come up at login) first.
        cx.background_executor().timer(Duration::from_secs(60)).await;
        loop {
            let (on, at) = cx.update(|cx| {
                let g = &AppState::config(cx).general;
                (g.check_updates, parse_check_time(&g.update_check_time).unwrap_or(0))
            });
            if on && !failed_lately() && due(load_state().last_check, chrono::Local::now(), at) {
                log::debug!("the daily update check is due");
                check(false, cx).await;
            }
            cx.background_executor().timer(Duration::from_secs(60)).await;
        }
    })
    .detach();
}

/// The user opened Captare (started it, or opened its window from the tray): check for
/// a newer version now instead of waiting for the daily time, and offer it if there is
/// one (a skipped version stays quiet). At most once every 10 minutes; off with "Check
/// for Updates".
pub fn check_on_open(cx: &mut App) {
    if !AppState::config(cx).general.check_updates || failed_lately() || now().saturating_sub(load_state().last_check) < 10 * 60 {
        return log::debug!("no update check on opening: {}", if !AppState::config(cx).general.check_updates { "turned off" } else { "the last one was less than 10 minutes ago" });
    }
    cx.spawn(async move |cx| {
        // After the window's first frame, so opening stays instant.
        cx.background_executor().timer(Duration::from_secs(3)).await;
        check(false, cx).await;
    })
    .detach();
}

/// When a check last failed (offline, GitHub unreachable); 0 = the last one worked. Such a
/// check doesn't count as the day's: it is tried again after [`RETRY_AFTER`].
static FAILED_AT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
/// Seconds between a failed check and the next one.
const RETRY_AFTER: u64 = 10 * 60;

fn failed_lately() -> bool {
    now().saturating_sub(FAILED_AT.load(std::sync::atomic::Ordering::Relaxed)) < RETRY_AFTER
}

/// Note the outcome of a check: only one that got an answer counts as done.
fn note_check(state: &mut UpdateState, ok: bool) {
    let t = now();
    FAILED_AT.store(if ok { 0 } else { t }, std::sync::atomic::Ordering::Relaxed);
    if ok {
        state.last_check = t;
    }
}

static AVAILABLE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Whether a check found a newer version (not skipped).
pub fn update_available() -> bool {
    AVAILABLE.load(std::sync::atomic::Ordering::Relaxed)
}

fn set_available(on: bool, cx: &mut App) {
    AVAILABLE.store(on, std::sync::atomic::Ordering::Relaxed);
    apply_badge(cx);
}

/// Show or hide the tray badge from the state and the "Update Badge" setting.
pub fn apply_badge(cx: &mut App) {
    let on = update_available() && AppState::config(cx).general.update_badge;
    if on != crate::icon::badge_on() {
        log::debug!("update badge {}", if on { "shown" } else { "hidden" });
        crate::icon::set_badge(on);
        if let Some(t) = cx.global::<crate::app::TrayGlobal>().0.as_ref() {
            t.refresh_icon();
        }
    }
}

/// "Check Now" in Settings.
pub fn check_now(cx: &mut App) {
    cx.spawn(async move |cx| check(true, cx).await).detach();
}

static CHECKING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Whether a check or an update download is running (Settings disables "Check Now").
pub fn busy() -> bool {
    CHECKING.load(std::sync::atomic::Ordering::SeqCst)
}

struct Busy;
impl Busy {
    fn take() -> Option<Busy> {
        (!CHECKING.swap(true, std::sync::atomic::Ordering::SeqCst)).then_some(Busy)
    }
}
impl Drop for Busy {
    fn drop(&mut self) {
        CHECKING.store(false, std::sync::atomic::Ordering::SeqCst);
    }
}

static OFFERING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// The update dialog is open (one at a time).
struct Offering;
impl Offering {
    fn take() -> Option<Offering> {
        (!OFFERING.swap(true, std::sync::atomic::Ordering::SeqCst)).then_some(Offering)
    }
}
impl Drop for Offering {
    fn drop(&mut self) {
        OFFERING.store(false, std::sync::atomic::Ordering::SeqCst);
    }
}

async fn check(manual: bool, cx: &mut AsyncApp) {
    let Some(_busy) = Busy::take() else { return log::debug!("update check left out: one is running already") };
    log::info!("{} update check (running {})", if manual { "manual" } else { "automatic" }, current());
    cx.update(|cx| cx.refresh_windows());
    let settings = cx.update(|cx| AppState::config(cx).upload.clone());
    let result = cx.background_spawn(async move { fetch_latest(&settings) }).await;
    let state = update_state(|s| {
        note_check(s, result.is_ok());
        if let Ok(rel) = &result {
            s.available = if is_newer(&rel.version, current()) { rel.version.clone() } else { String::new() };
        }
        s.clone()
    });
    if let Ok(rel) = &result {
        let show = !state.available.is_empty() && (manual || state.skipped != rel.version);
        cx.update(|cx| set_available(show, cx));
    }
    if let Ok(rel) = &result {
        let rel = rel.clone();
        cx.update(|cx| crate::ffmpeg::check_for_update(manual, rel, cx));
    }
    match result {
        Err(e) if manual => cx.update(|cx| crate::pipeline::error(tr("Cannot check for updates"), &e, cx)),
        Err(e) => log::warn!("update check failed, next try in {} minutes: {e:#}", RETRY_AFTER / 60),
        Ok(rel) if !is_newer(&rel.version, current()) => {
            log::info!("update check: {} is up to date (latest {})", current(), rel.version);
            if manual {
                cx.update(|cx| crate::ui::dialogs::show_message(tr("Captare Is Up to Date"), &trf!("You have the latest version, {version}.", version = current()), cx));
            }
        }
        Ok(rel) if !manual && state.skipped == rel.version => log::info!("update check: {} is available but skipped", rel.version),
        Ok(rel) => {
            log::info!("update check: {} is available", rel.version);
            drop(_busy);
            cx.update(|cx| cx.refresh_windows());
            offer(rel, manual, cx).await;
        }
    }
    cx.update(|cx| cx.refresh_windows());
}

/// Ask whether to install `rel`, then do it.
async fn offer(rel: Release, manual: bool, cx: &mut AsyncApp) {
    let heading = trf!("Captare {version} Is Available", version = rel.version);
    // The check's busy mark is gone while the dialog is open: a second check (Check Now,
    // opening the window) brings this dialog to the front instead of opening another.
    let Some(offering) = Offering::take() else {
        cx.update(|cx| crate::ui::confirm::raise(&heading, cx));
        return log::debug!("Captare {} is being offered already", rel.version);
    };
    let kind = cx.background_spawn(async { install_kind() }).await;
    let asset_ok = rel.assets.iter().any(|a| kind.matches_asset(&a.name));
    let installs = kind.installs_itself() && asset_ok;
    log::info!(
        "offering Captare {} for a {kind:?} install: {}",
        rel.version,
        if installs { "Captare installs it" } else if asset_ok || !kind.installs_itself() { "only the download page, this kind can't be updated from Captare" } else { "only the download page, the release has no file for it" }
    );
    let settings = cx.update(|cx| AppState::config(cx).upload.clone());
    let (version, notes) = (rel.version.clone(), rel.notes.clone());
    let changes = cx.background_spawn(async move { changes(&version, &notes, &settings) }).await;
    let spec = crate::ui::confirm::Confirm {
        title: tr("Update").into(),
        heading,
        warning: Vec::new(),
        message: if installs {
            trf!("You have {current}. Download and install the new version now? Captare restarts when it's done.", current = current())
        } else {
            trf!("You have {current}. Open the download page?", current = current())
        },
        details: Vec::new(),
        changes,
        confirm: if installs { tr("Download and Install").into() } else { tr("Open Download Page").into() },
        cancel: tr("Later").into(),
        danger: false,
        checkbox: (!manual).then(|| tr("Skip This Version").into()),
        type_to_confirm: None,
    };
    let answer = crate::ui::confirm::ask(spec, cx).await;
    drop(offering);
    log::info!("update to {}: {}{}", rel.version, if answer.confirmed { "accepted" } else { "not now" }, if answer.checked { ", skip this version" } else { "" });
    if answer.checked {
        update_state(|s| s.skipped = rel.version.clone());
        cx.update(|cx| set_available(false, cx));
    }
    if !answer.confirmed {
        return;
    }
    if !installs {
        if let Err(e) = captare_capture::portal::open_uri(&rel.page) {
            cx.update(|cx| crate::pipeline::error(tr("Update"), &e, cx));
        }
        return;
    }
    let Some(_busy) = Busy::take() else { return log::warn!("the update to {} is not downloaded: a check is running", rel.version) };
    cx.update(|cx| {
        crate::pipeline::notify_text(trf!("Downloading Captare {version}…", version = rel.version), "", cx);
        cx.refresh_windows();
    });
    let settings = cx.update(|cx| AppState::config(cx).upload.clone());
    let version = rel.version.clone();
    let prepared = cx.background_spawn(async move { prepare(&rel, kind, &settings) }).await;
    match prepared {
        Ok((file, sha)) => {
            wait_for_recording(cx).await;
            log::info!("installing Captare {version} from {}", file.display());
            let installed = cx.background_spawn(async move { install(kind, &file, &sha) }).await;
            match installed {
                Ok(Restart::Now(exe)) => {
                    // One may have been started while the package was installed.
                    wait_for_recording(cx).await;
                    cx.update(|cx| restart(exe, cx))
                }
                Ok(Restart::ByInstaller) => {
                    log::info!("the installer was started; quitting so it can replace Captare");
                    cx.update(crate::app::quit_app)
                }
                Err(e) => cx.update(|cx| crate::pipeline::error(tr("Update failed"), &e, cx)),
            }
        }
        Err(e) => cx.update(|cx| crate::pipeline::error(tr("Update failed"), &e, cx)),
    }
    cx.update(|cx| cx.refresh_windows());
}

/// Installing ends Captare: wait until no recording runs or is being finished, and no
/// editor has unsaved changes.
async fn wait_for_recording(cx: &mut AsyncApp) {
    let recording = |cx: &mut AsyncApp| cx.update(|cx| crate::ui::recording::is_busy(cx));
    let editing = |cx: &mut AsyncApp| cx.update(|cx| crate::ui::csd::unsaved(cx).is_some());
    if recording(cx) {
        log::info!("the update waits for the recording to finish");
        cx.update(|cx| crate::pipeline::notify_text(tr("Update"), tr("The update is installed when the recording is finished."), cx));
    } else if editing(cx) {
        log::info!("the update waits for unsaved edits");
        cx.update(|cx| crate::pipeline::notify_text(tr("Update"), tr("The update is installed when you have saved your edits or closed the editor."), cx));
    }
    while recording(cx) || editing(cx) {
        cx.background_executor().timer(Duration::from_millis(500)).await;
    }
}

/// Download the release file for `kind` and verify it; returns where it is and its
/// SHA-256 (checked again right before it runs).
fn prepare(rel: &Release, kind: InstallKind, settings: &captare_core::config::UploadSettings) -> Result<(PathBuf, String)> {
    let asset = rel.assets.iter().find(|a| kind.matches_asset(&a.name)).ok_or_else(|| anyhow!("the release has no file for this kind of install"))?;
    log::debug!("{} ({} bytes) is the file for {kind:?}", asset.name, asset.size);
    let agent = agent(settings, Duration::from_secs(15 * 60))?;
    let sums = signed_sums(rel, &agent)?;
    check_version(&sums, &asset.name, &rel.version)?;
    let sha = checksum_for(&sums, &asset.name).ok_or_else(|| anyhow!("{} is not in SHA256SUMS.txt", asset.name))?;
    // Only a plain file name may come from the release.
    if asset.name.contains(['/', '\\']) || asset.name.starts_with('.') {
        bail!("unexpected file name {:?}", asset.name);
    }
    let dest = match kind {
        // Next to the AppImage, so the final rename stays on one filesystem.
        InstallKind::AppImage => {
            let current = programs::appimage().ok_or_else(|| anyhow!("Captare doesn't run from an AppImage"))?;
            let dir = current.parent().ok_or_else(|| anyhow!("no folder for {}", current.display()))?.to_path_buf();
            dir.join(format!(".{}.update", asset.name))
        }
        _ => {
            let dir = captare_core::paths::cache_dir().join("updates");
            std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
            // Leftovers of earlier updates.
            if let Ok(rd) = std::fs::read_dir(&dir) {
                for e in rd.flatten() {
                    let _ = std::fs::remove_file(e.path());
                }
            }
            dir.join(&asset.name)
        }
    };
    if asset.size > MAX_DOWNLOAD {
        bail!("{} is unexpectedly large", asset.name);
    }
    download(&agent, &asset.name, &asset.browser_download_url, &sha, &dest)?;
    Ok((dest, sha))
}

enum Restart {
    /// Start this program, then quit.
    Now(PathBuf),
    /// The installer starts Captare again once it has finished; quit now so it can
    /// replace the program.
    ByInstaller,
}

/// Install the verified `file` (SHA-256 `sha`). Between the check and the install another
/// program of the same user could swap the file, so it is checked again where that
/// can't happen any more: on Linux as root in a private copy, on Windows while the file
/// is locked against changes.
fn install(kind: InstallKind, file: &Path, sha: &str) -> Result<Restart> {
    use std::process::Command;
    let run = |c: &mut Command| -> Result<()> {
        let t = std::time::Instant::now();
        let st = c.status().with_context(|| format!("running {:?}", c.get_program()))?;
        log::info!("{:?} ended with {st} after {} ms", c.get_program(), crate::trail::ms(t));
        if !st.success() {
            bail!("{:?} failed ({st}); the update was not installed", c.get_program());
        }
        Ok(())
    };
    match kind {
        InstallKind::AppImage => {
            let current = programs::appimage().ok_or_else(|| anyhow!("Captare doesn't run from an AppImage"))?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(file, std::fs::Permissions::from_mode(0o755))?;
            }
            std::fs::rename(file, &current).with_context(|| format!("replacing {}", current.display()))?;
            log::info!("{} replaced", current.display());
            Ok(Restart::Now(current))
        }
        InstallKind::Arch | InstallKind::Deb | InstallKind::Rpm => {
            // The desktop's polkit agent asks for the password. As root: copy the package
            // into a new folder only root can reach, check that copy, install it.
            let mut c = Command::new("pkexec");
            c.args(["/bin/sh", "-c", ROOT_INSTALL, "captare-update"]).arg(file).arg(sha);
            match kind {
                InstallKind::Arch => c.args(["pacman", "-U", "--noconfirm"]),
                InstallKind::Deb => c.args(["apt-get", "install", "-y"]),
                _ if which("dnf") => c.args(["dnf", "install", "-y"]),
                // openSUSE (plain `rpm` doesn't install what a package requires).
                _ if which("zypper") => c.args(["zypper", "--non-interactive", "install", "--allow-unsigned-rpm"]),
                _ => c.args(["rpm", "-U"]),
            };
            run(&mut c).map_err(|e| if which("pkexec") { e } else { anyhow!("pkexec is missing, so the package can't be installed from Captare. Install {} yourself.", file.display()) })?;
            let _ = std::fs::remove_file(file);
            Ok(Restart::Now(programs::current_exe()?))
        }
        InstallKind::WindowsSetup => {
            let locked = lock_and_check(file, sha)?;
            // /LAUNCH=1: the installer starts Captare when it's done (captare.iss).
            Command::new(file).args(["/SILENT", "/SUPPRESSMSGBOXES", "/NORESTART", "/CLOSEAPPLICATIONS", "/LAUNCH=1"]).spawn().context("starting the installer")?;
            // Stays locked until Captare exits (the installer reads it after we quit).
            std::mem::forget(locked);
            Ok(Restart::ByInstaller)
        }
        InstallKind::WindowsMsi => {
            let locked = lock_and_check(file, sha)?;
            // /passive shows progress only; the package starts Captare when it's done.
            Command::new("msiexec").arg("/i").arg(file).args(["/passive", "/norestart"]).spawn().context("starting msiexec")?;
            std::mem::forget(locked);
            Ok(Restart::ByInstaller)
        }
        InstallKind::Flatpak | InstallKind::Manual => bail!("Captare can't install updates for this kind of install"),
    }
}

/// Run by `pkexec /bin/sh -c` with: the package, its SHA-256, then the package manager
/// command. The package is copied into a fresh root-only folder and checked there, so it
/// can't be swapped any more between the check and the install.
const ROOT_INSTALL: &str = r#"set -eu
src=$1; sum=$2; shift 2
dir=$(mktemp -d)
trap 'rm -rf "$dir"' EXIT
pkg="$dir/$(basename "$src")"
cp -- "$src" "$pkg"
echo "$sum  $pkg" | sha256sum -c --quiet -
"$@" "$pkg"
"#;

/// Windows: open the installer so nothing can change or delete it while the returned file
/// is open, and check it again. If it then can't be started, dropping the file lets the
/// next try replace it.
#[cfg(windows)]
fn lock_and_check(file: &Path, sha: &str) -> Result<std::fs::File> {
    use std::os::windows::fs::OpenOptionsExt as _;
    const FILE_SHARE_READ: u32 = 1;
    let mut f = std::fs::OpenOptions::new().read(true).share_mode(FILE_SHARE_READ).open(file).with_context(|| format!("opening {}", file.display()))?;
    if !file_sha256(&mut f)?.eq_ignore_ascii_case(sha) {
        bail!("{} changed after it was checked; nothing was installed", file.display());
    }
    Ok(f)
}

#[cfg(not(windows))]
fn lock_and_check(file: &Path, sha: &str) -> Result<std::fs::File> {
    let mut f = std::fs::File::open(file)?;
    if !file_sha256(&mut f)?.eq_ignore_ascii_case(sha) {
        bail!("{} changed after it was checked; nothing was installed", file.display());
    }
    Ok(f)
}

fn which(cmd: &str) -> bool {
    std::env::var_os("PATH").is_some_and(|p| std::env::split_paths(&p).any(|d| d.join(cmd).is_file()))
}

/// Quit and start `exe` (the new version) in our place.
fn restart(exe: PathBuf, cx: &mut App) {
    // New `captare` processes stop handing their commands to this instance and wait
    // for it to exit (see main.rs).
    log::info!("restarting as {}", exe.display());
    crate::ipc::hold_commands(true);
    let mut c = std::process::Command::new(&exe);
    // The AppImage runtime sets these for the old image; the new one sets its own.
    for v in ["APPIMAGE", "APPDIR", "ARGV0", "OWD"] {
        c.env_remove(v);
    }
    match c.spawn() {
        Ok(_) => crate::app::quit_app(cx),
        Err(e) => {
            crate::ipc::hold_commands(false);
            crate::pipeline::error(tr("Update installed"), &anyhow!("restart Captare to use the new version ({e})"), cx)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn check_times() {
        assert_eq!(parse_check_time("00:00"), Some(0));
        assert_eq!(parse_check_time("9:05"), Some(9 * 60 + 5));
        assert_eq!(parse_check_time("23"), Some(23 * 60));
        assert_eq!(parse_check_time("24:00"), None);
        assert_eq!(parse_check_time("noon"), None);
    }

    #[test]
    fn the_daily_check_is_due_once_its_time_passed() {
        use chrono::TimeZone as _;
        let at = |h, m| chrono::Local.with_ymd_and_hms(2026, 12, 3, h, m, 0).unwrap();
        let ts = |d: chrono::DateTime<chrono::Local>| d.timestamp() as u64;
        // Midnight: checked at 00:30 today, so not again until tomorrow.
        assert!(!due(ts(at(0, 30)), at(15, 0), 0));
        // Last checked yesterday evening: due today.
        assert!(due(ts(at(0, 30)) - 3 * 3600, at(0, 31), 0));
        // 18:00: not yet at 17:59 when it ran yesterday at 18:00; due at 18:00.
        assert!(!due(ts(at(18, 0)) - 86400, at(17, 59), 18 * 60));
        assert!(due(ts(at(18, 0)) - 86400, at(18, 0), 18 * 60));
        // Never checked: due.
        assert!(due(0, at(12, 0), 0));
    }

    #[test]
    fn a_failed_check_is_not_the_days_check() {
        let mut s = UpdateState { last_check: 5, ..Default::default() };
        note_check(&mut s, false);
        assert_eq!(s.last_check, 5);
        assert!(failed_lately());
        note_check(&mut s, true);
        assert!(s.last_check > 5 && !failed_lately());
    }

    #[test]
    fn an_installer_that_did_not_start_can_be_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("setup.exe");
        std::fs::write(&f, b"setup").unwrap();
        let sha = file_sha256(&mut std::fs::File::open(&f).unwrap()).unwrap();
        assert!(lock_and_check(&f, &"0".repeat(64)).is_err());
        let locked = lock_and_check(&f, &sha).unwrap();
        if cfg!(windows) {
            assert!(std::fs::write(&f, b"swapped").is_err() && std::fs::remove_file(&f).is_err());
        }
        drop(locked);
        std::fs::remove_file(&f).unwrap();
    }

    #[test]
    fn picks_the_file_for_each_install() {
        let names = [
            "captare-0.1.2-1-x86_64.pkg.tar.zst",
            "captare-0.1.2-1.fc45.x86_64.rpm",
            "Captare-0.1.2-setup.exe",
            "Captare-0.1.2-x64.msi",
            "Captare-x86_64.AppImage",
            "Captare.flatpak",
            "captare_0.1.2-1_amd64.deb",
            "SHA256SUMS.txt",
        ];
        let pick = |k: InstallKind| names.iter().filter(|n| k.matches_asset(n)).copied().collect::<Vec<_>>();
        if cfg!(target_arch = "x86_64") {
            assert_eq!(pick(InstallKind::AppImage), ["Captare-x86_64.AppImage"]);
            assert_eq!(pick(InstallKind::Arch), ["captare-0.1.2-1-x86_64.pkg.tar.zst"]);
            assert_eq!(pick(InstallKind::Deb), ["captare_0.1.2-1_amd64.deb"]);
            assert_eq!(pick(InstallKind::Rpm), ["captare-0.1.2-1.fc45.x86_64.rpm"]);
        }
        assert_eq!(pick(InstallKind::WindowsSetup), ["Captare-0.1.2-setup.exe"]);
        assert_eq!(pick(InstallKind::WindowsMsi), ["Captare-0.1.2-x64.msi"]);
        assert!(pick(InstallKind::Flatpak).is_empty() && pick(InstallKind::Manual).is_empty());
    }

    #[test]
    fn only_the_release_key_signs_updates() {
        // Signed with the release key (openssl pkeyutl -sign -rawin).
        let sums = b"abc123  Captare-Setup.exe\n";
        let sig = "70f642a5147cba881de88a3048a49a791ee24d44f6025e971606436eb2e350223519c047fe83ed83aac805545f5348bdfb9a771bc244dadf781e480153aaac04";
        // The ML-DSA-65 half (tools/release-sign sign) of the same bytes.
        let pq = include_str!("updater_test.mldsa.sig");
        super::verify_signature(sums, sig, pq).unwrap();
        super::verify_signature(sums, &format!("{sig}\n"), pq).unwrap();
        assert!(super::verify_signature(b"abc124  Captare-Setup.exe\n", sig, pq).is_err(), "changed checksums");
        let mut bad = sig.to_string();
        bad.replace_range(0..2, "71");
        assert!(super::verify_signature(sums, &bad, pq).is_err(), "changed signature");
        assert!(super::verify_signature(sums, "zz", pq).is_err());
        // Ed25519 alone is not enough: the post-quantum signature must verify too.
        let mut bad_pq = pq.trim().to_string();
        let flipped = if bad_pq.starts_with('0') { "1" } else { "0" };
        bad_pq.replace_range(0..1, flipped);
        assert!(super::verify_signature(sums, sig, &bad_pq).is_err(), "changed post-quantum signature");
        assert!(super::verify_signature(sums, sig, "").is_err(), "missing post-quantum signature");
    }

    #[test]
    fn an_old_signed_release_is_not_a_new_version() {
        let of = |v: &str| {
            let names = [
                format!("captare-{v}-1-x86_64.pkg.tar.zst"),
                format!("captare-{v}-1.fc45.x86_64.rpm"),
                format!("Captare-{v}-setup.exe"),
                format!("Captare-{v}-x64.msi"),
                "Captare-x86_64.AppImage".to_string(),
                "Captare.flatpak".to_string(),
                format!("captare_{v}-1_amd64.deb"),
            ];
            let sums: String = names.iter().map(|n| format!("{}  {n}\n", "a".repeat(64))).collect();
            (names, sums)
        };
        for v in ["0.1.8", "0.1.10", "1.2"] {
            let (names, sums) = of(v);
            for n in names {
                check_version(&sums, &n, v).unwrap();
                for other in ["9.9.9", "0.1.1", "0.1.80", "0", ""] {
                    assert!(check_version(&sums, &n, other).is_err(), "{n} as {other:?}");
                }
            }
        }
        assert_eq!(version_in("SHA256SUMS.txt"), None);
        assert!(check_version("", "Captare-x86_64.AppImage", "0.1.8").is_err());
    }

    #[test]
    fn reads_checksums() {
        let a = "a".repeat(64);
        let b = "B".repeat(64);
        let sums = format!("{a}  Captare-x86_64.AppImage\n{b} *captare_0.1.2-1_amd64.deb\nnot a line\n");
        assert_eq!(checksum_for(&sums, "Captare-x86_64.AppImage"), Some(a));
        assert_eq!(checksum_for(&sums, "captare_0.1.2-1_amd64.deb"), Some("b".repeat(64)));
        assert_eq!(checksum_for(&sums, "Captare.flatpak"), None);
    }
}
