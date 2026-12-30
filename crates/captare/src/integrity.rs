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
/// A run came due while another was going: it follows that one.
static MISSED: AtomicBool = AtomicBool::new(false);
/// Bumped by Check All Files Now and setting changes: a planned run that sees another
/// number was replaced.
static PLAN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn now() -> i64 {
    chrono::Utc::now().timestamp()
}

/// The size and date of a file, see [`integrity::stamp`].
type Stamp = (u64, i64);

pub fn stamp_of(path: &Path) -> std::io::Result<Stamp> {
    Ok(integrity::stamp(&std::fs::metadata(path)?))
}

/// Held while a file is looked at and its hash recorded, so of two records the later is right.
/// Not the database's lock: the UI waits for that one, and a network share can be slow to answer.
static RECORDING: Mutex<()> = Mutex::new(());

/// Record `hash` for the file at `path`, which must still have the size and date (`stamp`) it had
/// when it was read or written (`false`: it was written again, and `hash` is the older
/// contents').
fn record(hist: &Mutex<History>, path: &Path, hash: String, stamp: Stamp) -> anyhow::Result<bool> {
    let _one = RECORDING.lock().unwrap_or_else(|e| e.into_inner());
    let (size, modified) = stamp_of(path)?;
    if stamp != (size, modified) {
        return Ok(false);
    }
    let h = hist.lock().map_err(|_| anyhow::anyhow!("the history database is unavailable"))?;
    h.record_hash(path, &Record { hash, size, modified, verified: now(), corrupt: false })?;
    Ok(true)
}

/// Read the file at `path` and record its hash; again when it is written meanwhile.
/// `hash` reads it.
fn record_read(hist: &Mutex<History>, path: &Path, mut hash: impl FnMut() -> std::io::Result<String>) -> anyhow::Result<()> {
    for _ in 0..5 {
        let stamp = stamp_of(path)?;
        if record(hist, path, hash()?, stamp)? {
            return Ok(());
        }
        log::debug!("{} was written while its hash was taken: once more", path.display());
    }
    anyhow::bail!("the file keeps changing")
}

/// Compare the file at `path` with its record. Whether it matches (`None`: a hash of an unknown
/// kind), and its size and date when they aren't the recorded ones. `before`: those it had when
/// `matches` began to read it. A file written during that counts as changed, not as damaged,
/// also when its size and date are the recorded ones again afterwards.
fn compare(rec: &Record, path: &Path, before: Stamp, matches: impl FnOnce() -> std::io::Result<Option<bool>>) -> std::io::Result<(Option<bool>, Option<Stamp>)> {
    let mut ok = matches()?;
    let after = stamp_of(path)?;
    if before != after && ok == Some(true) {
        // What matched isn't what is there now.
        ok = Some(false);
    }
    Ok((ok, (before != after || after != (rec.size, rec.modified)).then_some(after)))
}

/// Record the hash of a file Captare just wrote, from the `bytes` it wrote (the file isn't
/// read back). `written`: its size and date right after that; when they are others by now, the
/// file is someone else's version and gets no hash. Logs and goes on when it can't: a missing
/// hash only means no check.
pub fn record_bytes(hist: &Mutex<History>, settings: &Integrity, path: &Path, bytes: &[u8], written: std::io::Result<Stamp>) {
    if !settings.enabled {
        return;
    }
    let started = std::time::Instant::now();
    let hash = integrity::hash_bytes(settings.algorithm, bytes);
    match written.map_err(anyhow::Error::from).and_then(|w| record(hist, path, hash, w)) {
        Ok(false) => log::info!("{} was written again already: no hash is recorded", path.display()),
        Ok(true) => log::debug!("{} hashed with {} in {} ms", path.display(), settings.algorithm.label(), started.elapsed().as_millis()),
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
    match record_read(hist, path, || integrity::hash_file(settings.algorithm, path, &STOP)) {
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
                let (ok, moved) = compare(&rec, &p, stamp_of(&p)?, || integrity::matches(&rec.hash, &p, &STOP))?;
                // A matching file whose date alone moved (copied back, touched) is whole:
                // its record follows it.
                let new = match (ok, moved) {
                    (Some(true), _) => {
                        let (size, modified) = moved.unwrap_or((rec.size, rec.modified));
                        Some(Record { size, modified, verified: now(), corrupt: false, ..rec.clone() })
                    }
                    (Some(false), None) => Some(Record { verified: now(), corrupt: true, ..rec.clone() }),
                    _ => None,
                };
                if let (Some(new), Ok(h)) = (new, hist.lock())
                    && let Err(e) = h.update_hash(&p, &rec, &new)
                {
                    log::warn!("integrity: what the check of {} found can't be kept: {e:#}", p.display());
                }
                anyhow::Ok(Some((ok, moved.is_some(), rec.hash.split(':').next().unwrap_or_default().to_string())))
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
        if !settings.enabled {
            return;
        }
        if RUNNING.swap(true, Ordering::Relaxed) {
            return MISSED.store(true, Ordering::Relaxed);
        }
        let (changed, next) = cx.background_spawn(async move { run(&hist, &settings) }).await;
        RUNNING.store(false, Ordering::Relaxed);
        cx.update(|cx| {
            if changed {
                crate::ui::main_window::refresh_history(cx);
            }
            let replaced = PLAN.load(Ordering::Relaxed) != id;
            if let Some(next) = after_run(MISSED.swap(false, Ordering::Relaxed), replaced, next) {
                plan(next, cx);
            }
        });
    })
    .detach();
}

/// When to run again after a run that wants to at `next`. The run had the settings it began
/// with: one that came due meanwhile (`missed`) follows at once with those of now, and one that
/// is planned since (`replaced`) keeps its own time.
fn after_run(missed: bool, replaced: bool, next: Option<Duration>) -> Option<Duration> {
    match (missed, replaced) {
        (true, _) => Some(Duration::ZERO),
        (false, true) => None,
        (false, false) => next,
    }
}

/// One run: checks every file that is due. Returns whether any verdict changed, and when
/// the next run should be (`None`: only when asked).
fn run(hist: &Mutex<History>, settings: &Integrity) -> (bool, Option<Duration>) {
    let started = std::time::Instant::now();
    let due_before = if settings.recheck_days == 0 { 1 } else { now() - i64::from(settings.recheck_days) * 86_400 };
    let (mut checked, mut bad, mut bytes, mut changed) = (0usize, 0usize, 0u64, false);
    'run: loop {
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
                        continue;
                    }
                    rec.corrupt
                }
                // Changed size or date: marked as changed from the metadata alone; reading it
                // would tell nothing more.
                Ok(meta) if rec.verdict(&meta) == integrity::Verdict::Changed => rec.corrupt,
                Ok(meta) => match compare(&rec, &path, integrity::stamp(&meta), || integrity::matches(&rec.hash, &path, &STOP)) {
                    // Written while it was read.
                    Ok((Some(_), Some(_))) => rec.corrupt,
                    Ok((Some(ok), None)) => {
                        checked += 1;
                        bytes += meta.len();
                        if !ok {
                            bad += 1;
                            log::warn!("integrity: {} is damaged: its contents no longer match its {} hash", path.display(), rec.hash.split(':').next().unwrap_or_default());
                        }
                        !ok
                    }
                    Ok((None, _)) => {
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
            let new = Record { verified: now(), corrupt, ..rec.clone() };
            match hist.lock().map(|h| h.update_hash(&path, &rec, &new)) {
                Ok(Ok(kept)) => changed |= kept && corrupt != rec.corrupt,
                // The same files would come up again at once, for ever.
                Ok(Err(e)) => {
                    log::warn!("integrity: the checks stop, their results can't be kept: {e:#}");
                    break 'run;
                }
                Err(_) => break 'run,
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
        record_bytes(&hist, &settings, &good, b"a good picture", stamp_of(&good));
        record_bytes(&hist, &settings, &bad, b"a bad picture!", stamp_of(&bad));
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

    fn recorded(hist: &Mutex<History>, path: &Path) -> Record {
        hist.lock().unwrap().hash_record(path).unwrap().unwrap()
    }

    #[test]
    fn a_file_written_again_while_its_hash_is_taken_isnt_damaged() {
        let dir = tempfile::tempdir().unwrap();
        let hist = Mutex::new(History::open_in_memory().unwrap());
        let p = dir.path().join("a.png");
        std::fs::write(&p, b"first").unwrap();
        let mut reads = 0;
        record_read(&hist, &p, || {
            let hash = integrity::hash_file(HashAlgorithm::Blake3, &p, &STOP);
            reads += 1;
            if reads == 1 {
                // The editor saves once more after the first contents were read.
                std::fs::write(&p, b"second save").unwrap();
            }
            hash
        })
        .unwrap();
        assert_eq!((reads, recorded(&hist, &p).hash), (2, integrity::hash_bytes(HashAlgorithm::Blake3, b"second save")));
    }

    #[test]
    fn a_file_changed_before_its_hash_is_recorded_gets_none() {
        let dir = tempfile::tempdir().unwrap();
        let hist = Mutex::new(History::open_in_memory().unwrap());
        let settings = Integrity { enabled: true, algorithm: HashAlgorithm::Blake3, recheck_days: 7 };
        let p = dir.path().join("a.png");
        std::fs::write(&p, b"captured").unwrap();
        let written = stamp_of(&p);
        // Edited elsewhere during a long upload.
        std::fs::write(&p, b"edited meanwhile").unwrap();
        record_bytes(&hist, &settings, &p, b"captured", written);
        assert!(hist.lock().unwrap().hash_record(&p).unwrap().is_none());
    }

    #[test]
    fn a_file_put_back_during_a_check_isnt_damaged() {
        let dir = tempfile::tempdir().unwrap();
        let hist = Mutex::new(History::open_in_memory().unwrap());
        let settings = Integrity { enabled: true, algorithm: HashAlgorithm::Blake3, recheck_days: 7 };
        let p = dir.path().join("a.png");
        std::fs::write(&p, b"first").unwrap();
        record_file(&hist, &settings, &p);
        let rec = recorded(&hist, &p);
        // Another version was there when the check began; the recorded one is back at its end.
        let found = compare(&rec, &p, (rec.size + 1, rec.modified), || Ok(Some(false)));
        assert!(matches!(found, Ok((Some(false), Some(_)))), "changed, not damaged: {found:?}");
    }

    #[test]
    fn a_check_says_nothing_about_a_file_written_meanwhile() {
        let dir = tempfile::tempdir().unwrap();
        let hist = Mutex::new(History::open_in_memory().unwrap());
        let settings = Integrity { enabled: true, algorithm: HashAlgorithm::Blake3, recheck_days: 7 };
        let p = dir.path().join("a.png");
        std::fs::write(&p, b"first").unwrap();
        record_file(&hist, &settings, &p);
        let old = recorded(&hist, &p);
        // Written between the look at its date and the end of the reading.
        let found = compare(&old, &p, stamp_of(&p).unwrap(), || {
            std::fs::write(&p, b"second save").unwrap();
            integrity::matches(&old.hash, &p, &STOP)
        });
        assert!(matches!(found, Ok((Some(false), Some(_)))), "changed, not damaged: {found:?}");
        // Its new hash is recorded before the check of the old one ends.
        record_file(&hist, &settings, &p);
        let new = recorded(&hist, &p);
        assert!(!hist.lock().unwrap().update_hash(&p, &old, &Record { corrupt: true, ..old.clone() }).unwrap());
        assert_eq!(recorded(&hist, &p), new);
    }

    #[test]
    fn a_run_ends_when_its_results_cant_be_kept() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("history.db");
        let hist = Mutex::new(History::open(&db).unwrap());
        let settings = Integrity { enabled: true, algorithm: HashAlgorithm::Blake3, recheck_days: 7 };
        let p = dir.path().join("a.png");
        std::fs::write(&p, b"x").unwrap();
        record_file(&hist, &settings, &p);
        hist.lock().unwrap().recheck_all_hashes().unwrap();
        // Every write fails from here on, as on a full disk.
        rusqlite::Connection::open(&db).unwrap().execute_batch("CREATE TRIGGER full BEFORE UPDATE ON file_hashes BEGIN SELECT RAISE(ABORT, 'full'); END").unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || tx.send(run(&hist, &settings)));
        let (changed, next) = rx.recv_timeout(Duration::from_secs(20)).expect("it goes on for ever");
        assert!(!changed && next.is_some());
    }

    #[test]
    fn a_change_during_a_run_is_not_lost() {
        let old = Some(Duration::from_secs(30 * 86_400));
        assert_eq!(after_run(false, false, old), old);
        // Came due during the run (Check All Files Now, or a new period after "only when asked").
        assert_eq!(after_run(true, false, None), Some(Duration::ZERO));
        // Planned, but not due yet: the ending run must not replace it with the old period.
        assert_eq!(after_run(false, true, old), None);
    }

    #[test]
    fn nothing_is_recorded_with_the_checks_off() {
        let dir = tempfile::tempdir().unwrap();
        let hist = Mutex::new(History::open_in_memory().unwrap());
        let p = dir.path().join("a.png");
        std::fs::write(&p, b"x").unwrap();
        record_bytes(&hist, &Integrity { enabled: false, ..Default::default() }, &p, b"x", stamp_of(&p));
        record_file(&hist, &Integrity { enabled: false, ..Default::default() }, &p);
        assert_eq!(hist.lock().unwrap().hash_record(&p).unwrap(), None);
    }
}
