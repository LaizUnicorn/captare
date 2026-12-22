//! File integrity checks (see `captare_core::integrity`): recording the hash of each file
//! Captare writes, and the full checks that read files again now and then.
//!
//! The full checks run on one background thread, one file at a time, and only for files
//! last checked more than `recheck_days` ago (or all of them after Check All Files Now).
//! Between runs nothing polls: the next run is planned for when the soonest check falls
//! due (at least an hour away).

use crate::state::AppState;
use captare_core::history::History;
use captare_core::integrity::{self, Integrity, Record};
use gpui::{App, AppContext as _};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::Duration;

/// Set while quitting: a running check stops at its next piece.
pub static STOP: AtomicBool = AtomicBool::new(false);
/// A run is going (another isn't started beside it).
static RUNNING: AtomicBool = AtomicBool::new(false);
/// Bumped by Check All Files Now and setting changes: a planned run that sees another
/// number was replaced.
static PLAN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn now() -> i64 {
    chrono::Utc::now().timestamp()
}

fn record(hist: &Mutex<History>, path: &Path, hash: String) -> anyhow::Result<()> {
    let meta = std::fs::metadata(path)?;
    let (size, modified) = integrity::stamp(&meta);
    let r = Record { hash, size, modified, verified: now(), corrupt: false };
    hist.lock().map_err(|_| anyhow::anyhow!("the history database is unavailable"))?.record_hash(path, &r)?;
    Ok(())
}

/// Record the hash of a file Captare just wrote, from the `bytes` it wrote (the file isn't
/// read back). Logs and goes on when it can't: a missing hash only means no check.
pub fn record_bytes(hist: &Mutex<History>, settings: &Integrity, path: &Path, bytes: &[u8]) {
    if !settings.enabled {
        return;
    }
    let started = std::time::Instant::now();
    let hash = integrity::hash_bytes(settings.algorithm, bytes);
    match record(hist, path, hash) {
        Ok(()) => log::debug!("{} hashed with {} in {} ms", path.display(), settings.algorithm.label(), started.elapsed().as_millis()),
        Err(e) => log::warn!("cannot record the hash of {}: {e:#}", path.display()),
    }
}

/// Record the hash of a file Captare just wrote and no longer holds in memory (a
/// recording, an archive, a backup): reads it once.
pub fn record_file(hist: &Mutex<History>, settings: &Integrity, path: &Path) {
    if !settings.enabled {
        return;
    }
    let started = std::time::Instant::now();
    match integrity::hash_file(settings.algorithm, path, &STOP).map_err(anyhow::Error::from).and_then(|h| record(hist, path, h)) {
        Ok(()) => log::debug!("{} hashed with {} in {} ms", path.display(), settings.algorithm.label(), started.elapsed().as_millis()),
        Err(e) => log::warn!("cannot record the hash of {}: {e:#}", path.display()),
    }
}

/// The file at `path` is as it should be now (edited on purpose elsewhere): its hash is
/// taken again, so it is no longer marked.
pub fn accept(path: std::path::PathBuf, cx: &mut App) {
    let hist = AppState::get(cx).history.clone();
    let settings = Integrity { enabled: true, ..AppState::config(cx).integrity.clone() };
    log::info!("integrity: {} accepted as it is now", path.display());
    cx.spawn(async move |cx| {
        cx.background_spawn(async move { record_file(&hist, &settings, &path) }).await;
        cx.update(crate::ui::main_window::refresh_history);
    })
    .detach();
}

/// A file was written again by Captare (the editor saved over it): when a hash of it is
/// kept, it is taken again. Files without one (not Captare's) stay without.
pub fn rewritten(path: std::path::PathBuf, cx: &mut App) {
    let hist = AppState::get(cx).history.clone();
    let settings = AppState::config(cx).integrity.clone();
    cx.background_spawn(async move {
        let known = hist.lock().ok().and_then(|h| h.hash_record(&path).ok().flatten()).is_some();
        if known {
            record_file(&hist, &settings, &path);
        }
    })
    .detach();
}

/// Check one file now (History's Check File Integrity) and say what was found.
pub fn check_one(path: std::path::PathBuf, cx: &mut App) {
    use crate::i18n::tr;
    let hist = AppState::get(cx).history.clone();
    log::info!("integrity: checking {} now", path.display());
    cx.spawn(async move |cx| {
        let p = path.clone();
        let found = cx
            .background_spawn(async move {
                let rec = hist.lock().ok().and_then(|h| h.hash_record(&p).ok().flatten());
                let Some(rec) = rec else { return Ok(None) };
                let meta = std::fs::metadata(&p)?;
                let changed = rec.verdict(&meta) == integrity::Verdict::Changed;
                let ok = integrity::matches(&rec.hash, &p, &STOP)?;
                // A matching file whose date alone moved (copied back, touched) is whole:
                // its record follows it.
                if ok == Some(true) && changed {
                    let (size, modified) = integrity::stamp(&meta);
                    if let Ok(h) = hist.lock() {
                        let _ = h.record_hash(&p, &Record { size, modified, verified: now(), corrupt: false, ..rec.clone() });
                    }
                } else if let (Some(ok), false, Ok(h)) = (ok, changed, hist.lock()) {
                    let _ = h.set_hash_checked(&p, !ok, now());
                }
                anyhow::Ok(Some((ok, changed, rec.hash.split(':').next().unwrap_or_default().to_string())))
            })
            .await;
        cx.update(|cx| {
            let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            let accept = vec![(crate::command::Command::AcceptFile { path: path.clone() }, tr("Accept As It Is"))];
            match found {
                Ok(Some((Some(true), _, how))) => {
                    log::info!("integrity: {} matches its {how} hash", path.display());
                    crate::pipeline::notify(tr("The file is intact"), name, None, vec![], cx);
                }
                Ok(Some((Some(false), true, _))) => {
                    log::warn!("integrity: {} changed since it was saved", path.display());
                    crate::pipeline::notify(tr("The file changed since Captare saved it"), name, None, accept, cx);
                }
                Ok(Some((Some(false), false, _))) => {
                    log::warn!("integrity: {} is damaged", path.display());
                    crate::pipeline::notify(tr("The file is damaged"), trf_damaged(&name), None, accept, cx);
                }
                Ok(Some((None, _, how))) => crate::pipeline::notify(tr("The file can't be checked"), format!("{name}: {how}"), None, vec![], cx),
                Ok(None) => {
                    let record = vec![(crate::command::Command::AcceptFile { path: path.clone() }, tr("Record Its Hash"))];
                    crate::pipeline::notify(tr("No hash was recorded for this file"), tr("It was saved before integrity checks were on, or not by Captare"), None, record, cx);
                }
                Err(e) => crate::pipeline::error(tr("Checking the file failed"), &e, cx),
            }
            crate::ui::main_window::refresh_history(cx);
        });
    })
    .detach();
}

fn trf_damaged(name: &str) -> String {
    trf!("{name}: its contents no longer match the hash taken when it was saved", name = name)
}

/// Plan the full checks: the first a few minutes after start, so they never slow it down.
pub fn start(cx: &mut App) {
    plan(Duration::from_secs(180), cx);
}

/// Check All Files Now: every recorded file is read and compared, starting at once.
pub fn check_all_now(cx: &mut App) {
    let hist = AppState::get(cx).history.clone();
    log::info!("integrity: checking every recorded file now");
    cx.spawn(async move |cx| {
        let n = cx.background_spawn(async move { hist.lock().ok().map(|h| h.recheck_all_hashes()) }).await;
        if let Some(Ok(n)) = n {
            log::info!("integrity: {n} file(s) to check");
        }
        cx.update(|cx| plan(Duration::ZERO, cx));
    })
    .detach();
}

fn plan(after: Duration, cx: &mut App) {
    let id = PLAN.fetch_add(1, Ordering::Relaxed) + 1;
    cx.spawn(async move |cx| {
        cx.background_executor().timer(after).await;
        if PLAN.load(Ordering::Relaxed) != id || STOP.load(Ordering::Relaxed) {
            return;
        }
        let (settings, hist) = cx.update(|cx| (AppState::config(cx).integrity.clone(), AppState::get(cx).history.clone()));
        if !settings.enabled || RUNNING.swap(true, Ordering::Relaxed) {
            return;
        }
        let (changed, next) = cx.background_spawn(async move { run(&hist, &settings) }).await;
        RUNNING.store(false, Ordering::Relaxed);
        cx.update(|cx| {
            if changed {
                crate::ui::main_window::refresh_history(cx);
            }
            if let Some(next) = next {
                plan(next, cx);
            }
        });
    })
    .detach();
}

/// One run: checks every file that is due. Returns whether any verdict changed, and when
/// the next run should be (`None`: only when asked).
fn run(hist: &Mutex<History>, settings: &Integrity) -> (bool, Option<Duration>) {
    let started = std::time::Instant::now();
    let due_before = if settings.recheck_days == 0 { 1 } else { now() - i64::from(settings.recheck_days) * 86_400 };
    let (mut checked, mut bad, mut bytes, mut changed) = (0usize, 0usize, 0u64, false);
    loop {
        let batch = match hist.lock().map(|h| h.hashes_due(due_before, 64)) {
            Ok(Ok(b)) => b,
            Ok(Err(e)) => {
                log::warn!("integrity: cannot read the recorded hashes: {e:#}");
                break;
            }
            Err(_) => break,
        };
        if batch.is_empty() {
            break;
        }
        for (path, rec) in batch {
            if STOP.load(Ordering::Relaxed) {
                return (changed, None);
            }
            let corrupt = match std::fs::metadata(&path) {
                Err(_) => {
                    // Gone: forgotten unless an entry still names it (it may come back).
                    if hist.lock().ok().and_then(|h| h.forget_hash_if_unlisted(&path).ok()) == Some(true) {
                        log::debug!("integrity: {} is gone, its hash forgotten", path.display());
                    } else if let Ok(h) = hist.lock() {
                        let _ = h.set_hash_checked(&path, rec.corrupt, now());
                    }
                    continue;
                }
                // Changed size or date: marked as changed from the metadata alone; reading it
                // would tell nothing more.
                Ok(meta) if rec.verdict(&meta) == integrity::Verdict::Changed => rec.corrupt,
                Ok(meta) => match integrity::matches(&rec.hash, &path, &STOP) {
                    Ok(Some(ok)) => {
                        checked += 1;
                        bytes += meta.len();
                        if !ok {
                            bad += 1;
                            log::warn!("integrity: {} is damaged: its contents no longer match its {} hash", path.display(), rec.hash.split(':').next().unwrap_or_default());
                        }
                        !ok
                    }
                    Ok(None) => {
                        log::debug!("integrity: {} has a hash of an unknown kind, left as it is", path.display());
                        rec.corrupt
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => return (changed, None),
                    Err(e) => {
                        log::warn!("integrity: cannot read {} to check it: {e}", path.display());
                        rec.corrupt
                    }
                },
            };
            changed |= corrupt != rec.corrupt;
            if let Ok(h) = hist.lock() {
                let _ = h.set_hash_checked(&path, corrupt, now());
            }
            // A breather between files: the disk and the processor stay free for the user.
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    if checked > 0 {
        log::info!("integrity: {checked} file(s) checked ({} MB) in {} s, {bad} damaged", bytes / 1_000_000, started.elapsed().as_secs());
    }
    if settings.recheck_days == 0 {
        return (changed, None);
    }
    let period = i64::from(settings.recheck_days) * 86_400;
    let next = hist.lock().ok().and_then(|h| h.oldest_hash_check().ok().flatten()).map(|oldest| oldest + period - now());
    // At least an hour apart; with nothing recorded yet, after one period.
    let secs = next.unwrap_or(period).max(3600) as u64;
    (changed, Some(Duration::from_secs(secs)))
}

/// Settings changed: the next run follows the new period (or stops).
pub fn settings_changed(before: &Integrity, after: &Integrity, cx: &mut App) {
    if before.enabled != after.enabled || before.recheck_days != after.recheck_days {
        plan(Duration::from_secs(5), cx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use captare_core::integrity::HashAlgorithm;

    #[test]
    fn a_run_finds_a_damaged_file_and_leaves_a_good_one() {
        let dir = tempfile::tempdir().unwrap();
        let hist = Mutex::new(History::open_in_memory().unwrap());
        let settings = Integrity { enabled: true, algorithm: HashAlgorithm::Blake3, recheck_days: 7 };
        let good = dir.path().join("good.png");
        let bad = dir.path().join("bad.png");
        std::fs::write(&good, b"a good picture").unwrap();
        std::fs::write(&bad, b"a bad picture!").unwrap();
        record_bytes(&hist, &settings, &good, b"a good picture");
        record_bytes(&hist, &settings, &bad, b"a bad picture!");
        // Damaged in place: same size and date, other contents.
        let meta = std::fs::metadata(&bad).unwrap();
        std::fs::write(&bad, b"a bad picture?").unwrap();
        std::fs::File::options().write(true).open(&bad).unwrap().set_modified(meta.modified().unwrap()).unwrap();
        hist.lock().unwrap().recheck_all_hashes().unwrap();
        let (changed, next) = run(&hist, &settings);
        assert!(changed);
        assert!(next.unwrap() >= Duration::from_secs(3600));
        let h = hist.lock().unwrap();
        assert!(!h.hash_record(&good).unwrap().unwrap().corrupt);
        let rec = h.hash_record(&bad).unwrap().unwrap();
        assert!(rec.corrupt);
        assert_eq!(rec.verdict(&std::fs::metadata(&bad).unwrap()), integrity::Verdict::Corrupt);
    }

    #[test]
    fn nothing_is_recorded_with_the_checks_off() {
        let dir = tempfile::tempdir().unwrap();
        let hist = Mutex::new(History::open_in_memory().unwrap());
        let p = dir.path().join("a.png");
        std::fs::write(&p, b"x").unwrap();
        record_bytes(&hist, &Integrity { enabled: false, ..Default::default() }, &p, b"x");
        record_file(&hist, &Integrity { enabled: false, ..Default::default() }, &p);
        assert_eq!(hist.lock().unwrap().hash_record(&p).unwrap(), None);
    }
}
