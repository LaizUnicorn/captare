//! Archiving old captures: the daily run, "Archive Now", and what the viewer needs.
//! The work itself is in [`captare_tools::archive`].

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::Duration;

use anyhow::{bail, Result};
use captare_core::config::{ArchiveEncryption, Config, Secrets};
use captare_core::history::{ArchivedFile, EntryKind, History};
use captare_tools::archive::{self, KeyKind, Lock, Options, SecretString};
use gpui::{App, AppContext as _};

use crate::i18n::tr;
use crate::state::AppState;

/// Secret key of the archive password.
pub const PASSWORD_KEY: &str = "archive.password";

/// One run at a time in this process; [`lock_file`] keeps other processes out.
static RUNNING: AtomicBool = AtomicBool::new(false);
/// Set to stop the running archive at the next file.
pub static CANCEL: AtomicBool = AtomicBool::new(false);

/// Something has been archived (kept so menus needn't ask the database on every frame).
static HAS_ARCHIVES: AtomicBool = AtomicBool::new(false);

pub fn has_archives() -> bool {
    HAS_ARCHIVES.load(Ordering::Relaxed)
}

pub fn set_has_archives() {
    HAS_ARCHIVES.store(true, Ordering::Relaxed);
}

pub fn is_running() -> bool {
    RUNNING.load(Ordering::Relaxed)
}

/// What a run did.
#[derive(Debug, Default, Clone)]
pub struct Summary {
    pub archives: usize,
    pub files: usize,
    /// Files changed after they were packed (left in place).
    pub kept: usize,
    pub bytes_in: u64,
    pub bytes_out: u64,
    pub errors: Vec<String>,
    /// Archives were locked to classic keys although post-quantum was chosen.
    pub classic_fallback: bool,
}

/// Folders that hold captures, per the settings.
pub fn roots(cfg: &Config) -> Vec<PathBuf> {
    let mut r = Vec::new();
    if cfg.archive.include_screenshots {
        r.push(cfg.output.screenshots_dir.clone());
    }
    if cfg.archive.include_recordings {
        r.push(cfg.recording.output_dir.clone());
    }
    r
}

/// How archives are locked with these settings.
pub fn lock(cfg: &Config, secrets: &Secrets) -> Result<Lock> {
    let a = &cfg.archive;
    if !a.encrypt {
        return Ok(Lock::None);
    }
    Ok(match a.encryption {
        ArchiveEncryption::Password => match secrets.get(PASSWORD_KEY).filter(|p| !p.is_empty()) {
            Some(p) => Lock::Password(SecretString::from(p.to_string())),
            None => bail!("{}", tr("Archive encryption needs a password; set one in Settings → Archive")),
        },
        ArchiveEncryption::PostQuantum | ArchiveEncryption::Classic => {
            if a.public_keys.iter().all(|k| k.trim().is_empty()) {
                bail!("{}", tr("Archive encryption needs a public key; add or create one in Settings → Archive"));
            }
            let preferred = if a.encryption == ArchiveEncryption::Classic { KeyKind::Classic } else { KeyKind::PostQuantum };
            Lock::Keys { keys: a.public_keys.clone(), preferred }
        }
    })
}

/// The kind of a file, from its extension.
pub fn kind_of(name: &str) -> EntryKind {
    let ext = name.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()).unwrap_or_default();
    match ext.as_str() {
        "png" | "jpg" | "jpeg" | "webp" | "gif" | "bmp" | "tif" | "tiff" | "ico" | "avif" | "jxl" => EntryKind::Image,
        "mp4" | "webm" | "mkv" | "mov" | "avi" | "m4v" => EntryKind::Video,
        "txt" | "md" | "log" | "json" | "csv" => EntryKind::Text,
        _ => EntryKind::File,
    }
}

/// Archive everything old enough, here and on the chosen destinations (`remote`; `None`
/// skips them). Blocking; `history` gets a record of every packed file.
pub fn run_blocking(cfg: &Config, lock: Lock, history: &Mutex<History>, remote: Option<&crate::archiving_remote::Env>, progress: &dyn Fn(&str)) -> Summary {
    let mut s = Summary::default();
    if RUNNING.swap(true, Ordering::SeqCst) {
        s.errors.push(tr("Archiving is already running").to_string());
        return s;
    }
    struct Done;
    impl Drop for Done {
        fn drop(&mut self) {
            RUNNING.store(false, Ordering::SeqCst);
            CANCEL.store(false, Ordering::SeqCst);
        }
    }
    let _done = Done;
    let Some(_lock) = lock_file() else {
        s.errors.push(tr("Archiving is running in another Captare").to_string());
        return s;
    };
    let groups = archive::plan(&roots(cfg), cfg.archive.older_than_days);
    let opts = Options { format: cfg.archive.format, level: cfg.archive.level, lock };
    for g in &groups {
        if CANCEL.load(Ordering::Relaxed) {
            s.errors.push(tr("Cancelled").to_string());
            break;
        }
        progress(&g.stem);
        let made = match archive::make(g, &opts, &CANCEL) {
            Ok(a) => a,
            Err(e) => {
                log::error!("archiving {}: {e:#}", g.dir.join(&g.stem).display());
                s.errors.push(format!("{}: {e:#}", g.stem));
                continue;
            }
        };
        if cfg.archive.encryption == ArchiveEncryption::PostQuantum && made.key_kind == Some(KeyKind::Classic) {
            s.classic_fallback = true;
        }
        // Record where every file went before the originals go.
        let recorded = (|| -> anyhow::Result<()> {
            let h = history.lock().map_err(|_| anyhow::anyhow!("the history database is unavailable"))?;
            let mut rows = Vec::with_capacity(g.members.len());
            for m in &g.members {
                let ids = h.ids_for_file(&m.path)?;
                let base = ArchivedFile {
                    id: 0,
                    archive: made.path.clone(),
                    member: m.name.clone(),
                    kind: kind_of(&m.name),
                    size: m.size,
                    modified: m.modified.into(),
                    history_id: None,
                    remote: None,
                };
                if ids.is_empty() {
                    rows.push(base);
                } else {
                    rows.extend(ids.into_iter().map(|id| ArchivedFile { history_id: Some(id), ..base.clone() }));
                }
            }
            h.add_archived(&rows)?;
            Ok(())
        })();
        if let Err(e) = recorded {
            // The archive is fine, but nothing would find the files in it: keep the originals.
            log::error!("recording {}: {e:#}", made.path.display());
            s.errors.push(format!("{}: {e:#}", g.stem));
            continue;
        }
        HAS_ARCHIVES.store(true, Ordering::Relaxed);
        let removed = archive::remove_originals(g);
        s.archives += 1;
        s.files += removed.files;
        s.kept += removed.kept;
        s.bytes_in += g.bytes();
        s.bytes_out += made.size;
        log::info!("archived {} files into {}", g.members.len(), made.path.display());
    }
    if let Some(env) = remote {
        for id in &cfg.archive.destinations {
            if CANCEL.load(Ordering::Relaxed) {
                break;
            }
            crate::archiving_remote::run_destination(env, id, &opts, history, &CANCEL, progress, &mut s);
        }
    }
    s
}

/// An exclusive lock shared by the app and `captare archive`, held while it lives.
fn lock_file() -> Option<std::fs::File> {
    let dir = captare_core::paths::data_dir();
    captare_core::fsutil::ensure_private_dir(&dir).ok()?;
    let f = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(dir.join("archive.lock")).ok()?;
    f.try_lock().ok()?;
    Some(f)
}

/// Run in the background and report in a notification. `manual` runs report even when
/// there was nothing to do.
pub fn run(manual: bool, cx: &mut App) {
    if is_running() {
        if manual {
            crate::pipeline::notify_text(tr("Archive"), tr("Archiving is already running"), cx);
        }
        return;
    }
    let cfg = AppState::config(cx).clone();
    let lock = match lock(&cfg, &AppState::get(cx).secrets) {
        Ok(l) => l,
        Err(e) => {
            crate::pipeline::error(tr("Archive"), &e, cx);
            return;
        }
    };
    let history = AppState::get(cx).history.clone();
    let env = crate::archiving_remote::Env { registry: AppState::get(cx).registry.clone(), config: cfg.clone(), secrets: AppState::get(cx).secrets.clone() };
    cx.spawn(async move |cx| {
        let s = cx.background_spawn(async move { run_blocking(&cfg, lock, &history, Some(&env), &|_| {}) }).await;
        cx.update(|cx| {
            crate::ui::tools_remote::save_secrets(captare_upload::browse::take_updated_secrets(), cx);
            report(&s, manual, cx);
            crate::ui::history_window::refresh(cx);
            crate::ui::archive_window::refresh(cx);
        });
    })
    .detach();
}

fn report(s: &Summary, manual: bool, cx: &App) {
    use crate::ui::widgets::human_size;
    if s.archives > 0 {
        let mut body = trf!(
            "{files} files into {archives} archives: {before} → {after}",
            files = s.files,
            archives = s.archives,
            before = human_size(s.bytes_in),
            after = human_size(s.bytes_out)
        );
        if s.kept > 0 {
            body.push('\n');
            body.push_str(&trf!("{count} files changed since they were packed and were kept", count = s.kept));
        }
        if s.classic_fallback {
            body.push('\n');
            body.push_str(tr("Locked with classic keys: no post-quantum key is set"));
        }
        if !s.errors.is_empty() {
            body.push('\n');
            body.push_str(&s.errors.join("\n"));
        }
        crate::pipeline::notify_text(tr("Old captures archived"), body, cx);
    } else if !s.errors.is_empty() {
        crate::pipeline::error(tr("Archive"), &anyhow::anyhow!("{}", s.errors.join("\n")), cx);
    } else if manual {
        crate::pipeline::notify_text(tr("Archive"), tr("Nothing is old enough to archive"), cx);
    }
}

/// The daily run: once a day while archiving is on, a few minutes after start.
pub fn start(cx: &mut App) {
    let history = AppState::get(cx).history.clone();
    cx.spawn(async move |cx| {
        let any = cx
            .background_spawn(async move {
                clean_scratch();
                history.lock().ok().and_then(|h| h.archived_files(None).ok()).is_some_and(|f| !f.is_empty())
            })
            .await;
        HAS_ARCHIVES.store(any, Ordering::Relaxed);
        if any {
            cx.update(|cx| cx.refresh_windows());
        }
        cx.background_executor().timer(Duration::from_secs(5 * 60)).await;
        loop {
            let due = cx.update(|cx| {
                let a = &AppState::config(cx).archive;
                let today = chrono::Local::now().format("%Y-%m-%d").to_string();
                (a.enabled && a.last_run != today && !is_running()).then_some(today)
            });
            if let Some(today) = due {
                cx.update(|cx| {
                    AppState::update_config(cx, |c| c.archive.last_run = today);
                    run(false, cx);
                });
            }
            cx.background_executor().timer(Duration::from_secs(30 * 60)).await;
        }
    })
    .detach();
}

/// Private folder for files taken out of archives to open, and decrypted copies.
pub fn scratch_dir() -> PathBuf {
    captare_core::paths::runtime_dir().join("archive-view")
}

/// Remove what the viewer took out in an earlier session.
pub fn clean_scratch() {
    let _ = std::fs::remove_dir_all(scratch_dir());
}
