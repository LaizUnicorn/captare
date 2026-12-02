//! Watch folders for new files (ShareX "Watch folders").

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use captare_core::config::WatchFolder;
use notify::{EventKind, RecursiveMode, Watcher};

/// Time a file's size must stay unchanged before it is reported.
const SETTLE: Duration = Duration::from_millis(500);

/// Keeps the watches alive; dropping it stops watching.
pub struct FolderWatcher {
    _watcher: notify::RecommendedWatcher,
    stop: Arc<AtomicBool>,
}

impl Drop for FolderWatcher {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

/// Case-insensitive wildcard match supporting `*` and `?`.
pub fn wildcard(pattern: &str, name: &str) -> bool {
    let p: Vec<char> = pattern.to_lowercase().chars().collect();
    let n: Vec<char> = name.to_lowercase().chars().collect();
    let (mut pi, mut ni, mut star, mut mark) = (0, 0, None, 0);
    while ni < n.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == n[ni]) {
            pi += 1;
            ni += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = Some(pi);
            mark = ni;
            pi += 1;
        } else if let Some(s) = star {
            pi = s + 1;
            mark += 1;
            ni = mark;
        } else {
            return false;
        }
    }
    p[pi..].iter().all(|c| *c == '*')
}

/// `filter` is a `;`/`,`-separated list such as `"*.png;*.jpg"`; empty matches all.
pub fn matches_filter(filter: &str, name: &str) -> bool {
    let pats: Vec<&str> = filter.split([';', ',', '|']).map(str::trim).filter(|s| !s.is_empty()).collect();
    pats.is_empty() || pats.iter().any(|p| wildcard(p, name))
}

fn is_temp(name: &str) -> bool {
    name.starts_with('.')
        || name.ends_with('~')
        || [".part", ".crdownload", ".tmp", ".swp", ".download", ".partial"].iter().any(|s| name.to_lowercase().ends_with(s))
}

/// `p` really lives under `root`: its parent resolves inside the root (no symlinked
/// directory on the way) and no directory between them is hidden (`.git`, `.ssh`, …).
fn inside_root(root: &Path, p: &Path) -> bool {
    let Ok(rel) = p.strip_prefix(root) else { return false };
    let hidden = rel.parent().is_some_and(|d| d.components().any(|c| c.as_os_str().to_string_lossy().starts_with('.')));
    if hidden {
        return false;
    }
    p.parent().and_then(|d| d.canonicalize().ok()).is_some_and(|d| d.starts_with(root))
}

struct Pending {
    size: u64,
    changed: Instant,
}

impl FolderWatcher {
    pub fn start(folders: Vec<WatchFolder>, on_new_file: impl Fn(PathBuf) + Send + 'static) -> Result<FolderWatcher> {
        let (tx, rx) = mpsc::channel::<notify::Result<notify::Event>>();
        // Never descend into symlinked directories: a link to ~/.ssh inside a watched tree
        // must not get its files uploaded.
        let cfg = notify::Config::default().with_follow_symlinks(false);
        let mut watcher = notify::RecommendedWatcher::new(tx, cfg).context("cannot create file watcher")?;
        let mut roots: Vec<(PathBuf, WatchFolder)> = Vec::new();
        for f in folders {
            let root = f.path.canonicalize().with_context(|| format!("watch folder {} not found", f.path.display()))?;
            let mode = if f.recursive { RecursiveMode::Recursive } else { RecursiveMode::NonRecursive };
            watcher.watch(&root, mode).with_context(|| format!("cannot watch {}", root.display()))?;
            roots.push((root, f));
        }
        let stop = Arc::new(AtomicBool::new(false));
        let stop2 = stop.clone();
        std::thread::Builder::new().name("captare-watch".into()).spawn(move || {
            let mut pending: HashMap<PathBuf, Pending> = HashMap::new();
            let mut emitted: HashSet<PathBuf> = HashSet::new();
            let folder_for = |p: &Path| -> Option<&(PathBuf, WatchFolder)> {
                roots.iter().filter(|(r, _)| p.starts_with(r)).max_by_key(|(r, _)| r.as_os_str().len())
            };
            while !stop2.load(Ordering::Relaxed) {
                match rx.recv_timeout(Duration::from_millis(100)) {
                    Ok(Ok(ev)) => {
                        if !matches!(ev.kind, EventKind::Create(_) | EventKind::Modify(_)) {
                            continue;
                        }
                        for p in ev.paths {
                            let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                            let Some((root, folder)) = folder_for(&p) else { continue };
                            if is_temp(&name) || !matches_filter(&folder.filter, &name) || emitted.contains(&p) || !inside_root(root, &p) {
                                continue;
                            }
                            // symlink_metadata: never report symlinks (they could point anywhere).
                            match std::fs::symlink_metadata(&p) {
                                Ok(m) if m.is_file() => {
                                    pending.insert(p, Pending { size: m.len(), changed: Instant::now() });
                                }
                                _ => {}
                            }
                        }
                    }
                    Ok(Err(e)) => log::warn!("watch error: {e}"),
                    Err(mpsc::RecvTimeoutError::Timeout) => {}
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                }
                let now = Instant::now();
                let mut ready = Vec::new();
                pending.retain(|p, st| match std::fs::symlink_metadata(p) {
                    Ok(m) if m.is_file() => {
                        if m.len() != st.size {
                            st.size = m.len();
                            st.changed = now;
                            true
                        } else if now.duration_since(st.changed) >= SETTLE {
                            ready.push(p.clone());
                            false
                        } else {
                            true
                        }
                    }
                    _ => false,
                });
                for p in ready {
                    if emitted.len() > 10_000 {
                        emitted.clear();
                    }
                    emitted.insert(p.clone());
                    on_new_file(p);
                }
            }
        })?;
        Ok(FolderWatcher { _watcher: watcher, stop })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wildcards() {
        assert!(wildcard("*.png", "Shot.PNG"));
        assert!(wildcard("shot_??.jpg", "shot_01.jpg"));
        assert!(!wildcard("*.png", "a.png.exe"));
        assert!(wildcard("*", "anything"));
        assert!(matches_filter("*.png; *.jpg", "x.jpg"));
        assert!(matches_filter("", "x.bin"));
        assert!(!matches_filter("*.png", "x.jpg"));
        assert!(is_temp("file.crdownload") && is_temp(".x") && !is_temp("a.png"));
    }

    #[cfg(unix)]
    #[test]
    fn root_confinement() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path().canonicalize().unwrap();
        let outside = tempfile::tempdir().unwrap();
        std::fs::create_dir(root.join("sub")).unwrap();
        std::fs::create_dir(root.join(".git")).unwrap();
        std::os::unix::fs::symlink(outside.path(), root.join("link")).unwrap();
        assert!(inside_root(&root, &root.join("a.png")));
        assert!(inside_root(&root, &root.join("sub/a.png")));
        assert!(!inside_root(&root, &root.join(".git/a.png")));
        assert!(!inside_root(&root, &root.join("link/a.png")));
    }

    #[test]
    fn detects_new_file() {
        let d = tempfile::tempdir().unwrap();
        let (tx, rx) = mpsc::channel();
        let w = FolderWatcher::start(
            vec![WatchFolder { path: d.path().to_path_buf(), filter: "*.png".into(), recursive: false, move_to_screenshots_dir: false }],
            move |p| {
                let _ = tx.send(p);
            },
        )
        .unwrap();
        std::thread::sleep(Duration::from_millis(100));
        std::fs::write(d.path().join("ignored.txt"), b"x").unwrap();
        std::fs::write(d.path().join("new.png"), b"png").unwrap();
        let got = rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(got.file_name().unwrap(), "new.png");
        assert!(rx.recv_timeout(Duration::from_millis(900)).is_err());
        drop(w);
    }
}
