//! Ending a recording without losing it: waiting for the encoder, checking its file, and
//! keeping what was recorded when a later step fails.

use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};

use super::{ffmpeg, no_window, path_arg};
use crate::util::last_lines;

/// The encoder is given up on after this long without reading or writing anything. (A
/// large MP4 is rewritten once at the end, which takes minutes on a slow disk.)
const STALL: Duration = Duration::from_secs(120);

/// A recording that could not be finished; what was recorded is in `files`.
#[derive(Debug)]
pub struct Kept {
    pub reason: String,
    pub files: Vec<PathBuf>,
}

impl Kept {
    /// The kept files, one per line.
    pub fn list(&self) -> String {
        list(&self.files)
    }
}

impl std::fmt::Display for Kept {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} (kept: {})", self.reason, self.files.iter().map(|p| p.display().to_string()).collect::<Vec<_>>().join(", "))
    }
}

impl std::error::Error for Kept {}

/// A finished recording.
#[derive(Debug)]
pub struct Finished {
    pub file: PathBuf,
    /// The sound could not be put into the video: it is in these files.
    pub separate_sound: Vec<PathBuf>,
}

/// `files`, one per line.
pub fn list(files: &[PathBuf]) -> String {
    files.iter().map(|p| p.display().to_string()).collect::<Vec<_>>().join("\n")
}

/// A name part for temporary files, different for every recording: one can start while
/// the last is still being finished.
pub(crate) fn temp_id() -> String {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let ms = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0);
    format!("{}-{ms}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed))
}

/// Notices when a value stops changing.
struct Stall {
    last: u64,
    since: Instant,
    limit: Duration,
}

impl Stall {
    fn new(limit: Duration, now: Instant) -> Stall {
        Stall { last: 0, since: now, limit }
    }

    /// `true` once `value` has been the same for longer than the limit.
    fn stalled(&mut self, value: u64, now: Instant) -> bool {
        if value != self.last {
            self.last = value;
            self.since = now;
        }
        now.duration_since(self.since) > self.limit
    }
}

/// Wait for the process writing the file, for as long as it gets on with it. `None`: it
/// hung and was killed.
pub(crate) fn wait_writer(c: &mut Child) -> Option<ExitStatus> {
    let mut stall = Stall::new(STALL, Instant::now());
    wait_until(c, |c| stall.stalled(bytes_moved(c), Instant::now()))
}

/// Wait for a process, at most `limit`. `None`: it was killed.
pub(crate) fn wait_at_most(c: &mut Child, limit: Duration) -> Option<ExitStatus> {
    let deadline = Instant::now() + limit;
    wait_until(c, |_| Instant::now() > deadline)
}

fn wait_until(c: &mut Child, mut give_up: impl FnMut(&Child) -> bool) -> Option<ExitStatus> {
    loop {
        match c.try_wait() {
            Ok(Some(st)) => return Some(st),
            Ok(None) if !give_up(c) => std::thread::sleep(Duration::from_millis(30)),
            _ => {
                log::warn!("a recording process (PID {}) does not end by itself: ending it", c.id());
                let _ = c.kill();
                let _ = c.wait();
                return None;
            }
        }
    }
}

/// Bytes the process has read and written so far.
#[cfg(windows)]
fn bytes_moved(c: &Child) -> u64 {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::System::Threading::{GetProcessIoCounters, IO_COUNTERS};
    let mut io = IO_COUNTERS::default();
    // SAFETY: the handle belongs to `c`, which outlives the call, as does the out-struct.
    match unsafe { GetProcessIoCounters(HANDLE(c.as_raw_handle()), &mut io) } {
        Ok(()) => io.ReadTransferCount.wrapping_add(io.WriteTransferCount),
        Err(_) => 0,
    }
}

#[cfg(not(windows))]
fn bytes_moved(c: &Child) -> u64 {
    // Linux only; elsewhere the writer just gets the time limit.
    let io = std::fs::read_to_string(format!("/proc/{}/io", c.id())).unwrap_or_default();
    io.lines().filter(|l| l.starts_with("rchar:") || l.starts_with("wchar:")).filter_map(|l| l.split_whitespace().nth(1)?.parse::<u64>().ok()).fold(0, u64::wrapping_add)
}

/// Whether `video` opens and holds a video frame. (An MP4 whose end was never written is
/// large but plays nowhere.)
pub(crate) fn playable(video: &Path) -> bool {
    let Ok(ff) = ffmpeg() else { return false };
    let mut c = Command::new(ff);
    c.args(["-hide_banner", "-loglevel", "error", "-nostdin", "-i"]).arg(path_arg(video));
    c.args(["-map", "0:v:0", "-c", "copy", "-frames:v", "1", "-f", "null", "-"]);
    c.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped());
    no_window(&mut c);
    match c.output() {
        Ok(out) if out.status.success() => true,
        Ok(out) => {
            log::debug!("{} can't be played ({}): {}", video.display(), out.status, last_lines(&String::from_utf8_lossy(&out.stderr)));
            false
        }
        Err(e) => {
            log::debug!("checking {} failed: {e}", video.display());
            false
        }
    }
}

/// Files up to this size are read whole to count their frames.
const COUNT_FRAMES_UP_TO: u64 = 200 << 20;

/// Log what is in the finished `video`: duration, streams, and its frames next to the
/// number `secs` at `fps` should give. Only with debug messages on.
pub(crate) fn log_contents(video: &Path, secs: f64, fps: u32) {
    if !log::log_enabled!(log::Level::Debug) {
        return;
    }
    let Some(ff) = captare_core::programs::installed_ffmpeg() else { return };
    let mut c = Command::new(ff);
    c.args(["-hide_banner", "-nostdin", "-i"]).arg(path_arg(video));
    // Without an output ffmpeg only prints what the file's header says.
    if std::fs::metadata(video).is_ok_and(|m| m.len() <= COUNT_FRAMES_UP_TO) {
        c.args(["-map", "0:v:0", "-c", "copy", "-f", "null", "-"]);
    }
    c.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped());
    no_window(&mut c);
    let Ok(out) = c.output() else { return };
    let text = String::from_utf8_lossy(&out.stderr);
    let input = text.split("Output #0").next().unwrap_or_default();
    let facts: Vec<&str> = input.lines().map(str::trim).filter(|l| l.starts_with("Duration:") || l.starts_with("Stream #")).collect();
    log::debug!("the recording's file: {}", facts.join("; "));
    if let Some(n) = text.rsplit_once("frame=").and_then(|(_, r)| r.split_whitespace().next()) {
        log::debug!("the recording has {n} frames; {secs:.1} s at {fps} fps are about {:.0}", secs * fps as f64);
    }
}

/// Move `from` over `to`, also across drives. `to` keeps its old content until the new
/// one is complete, and `from` stays when this fails.
pub(crate) fn replace_file(from: &Path, to: &Path) -> Result<()> {
    if std::fs::rename(from, to).is_ok() {
        return Ok(());
    }
    let mut name = to.file_name().unwrap_or_default().to_os_string();
    name.push(".part");
    let part = to.with_file_name(name);
    let r = std::fs::copy(from, &part).and_then(|_| std::fs::rename(&part, to));
    if r.is_err() {
        let _ = std::fs::remove_file(&part);
    }
    r.with_context(|| format!("writing {}", to.display()))?;
    let _ = std::fs::remove_file(from);
    Ok(())
}

/// A new file beside `output`, named after it: `<name><suffix>.<ext>`.
pub(crate) fn name_beside(output: &Path, suffix: &str, ext: &str) -> Result<PathBuf> {
    let stem = output.file_stem().unwrap_or_default().to_string_lossy();
    Ok(captare_core::fsutil::create_unique(&output.with_file_name(format!("{stem}{suffix}.{ext}")))?.0)
}

/// Move the recorded `files` from the temporary folder to beside `output` and return
/// where they are now. One that can't be moved stays where it is.
pub(crate) fn keep_beside(files: &[PathBuf], output: &Path) -> Vec<PathBuf> {
    let files: Vec<&PathBuf> = files.iter().filter(|p| std::fs::metadata(p).is_ok_and(|m| m.len() > 0)).collect();
    let many = files.len() > 1;
    files
        .into_iter()
        .enumerate()
        .map(|(i, p)| {
            if p.parent() == output.parent() {
                return p.clone();
            }
            let suffix = if many { format!("-part{}", i + 1) } else { String::new() };
            let ext = p.extension().unwrap_or_default().to_string_lossy();
            let Ok(to) = name_beside(output, &suffix, &ext) else { return p.clone() };
            match replace_file(p, &to) {
                Ok(()) => to,
                Err(e) => {
                    log::warn!("{} stays in the temporary folder: {e:#}", p.display());
                    let _ = std::fs::remove_file(&to);
                    p.clone()
                }
            }
        })
        .collect()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A folder of its own, removed afterwards.
    pub(crate) struct Dir(pub PathBuf);
    impl Dir {
        pub(crate) fn new() -> Dir {
            let d = std::env::temp_dir().join(format!("captare-rec-test-{}", temp_id()));
            std::fs::create_dir_all(&d).unwrap();
            Dir(d)
        }
        pub(crate) fn file(&self, name: &str, data: &[u8]) -> PathBuf {
            let p = self.0.join(name);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(&p, data).unwrap();
            p
        }
    }
    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn temporary_names_differ_per_recording() {
        assert_ne!(temp_id(), temp_id());
    }

    #[test]
    fn a_slow_writer_is_left_alone_and_a_hung_one_is_not() {
        let t = Instant::now();
        let at = |s: u64| t + Duration::from_secs(s);
        let mut w = Stall::new(Duration::from_secs(120), t);
        // Ten minutes of slow progress.
        for i in 1..=20 {
            assert!(!w.stalled(i, at(i * 30)));
        }
        assert!(!w.stalled(20, at(719)));
        assert!(w.stalled(20, at(721)));
    }

    #[test]
    fn replacing_keeps_the_source_when_it_fails() {
        let d = Dir::new();
        let (a, b) = (d.file("a", b"new"), d.file("b", b"old"));
        // The target can't be written: a folder is in its place.
        let blocked = d.0.join("folder");
        std::fs::create_dir_all(blocked.join("x")).unwrap();
        assert!(replace_file(&a, &blocked).is_err());
        assert_eq!(std::fs::read(&a).unwrap(), b"new");
        assert!(!d.0.join("folder.part").exists());
        replace_file(&a, &b).unwrap();
        assert_eq!(std::fs::read(&b).unwrap(), b"new");
        assert!(!a.exists());
    }

    #[test]
    fn kept_files_go_beside_the_output_without_overwriting() {
        let d = Dir::new();
        let first = d.file("out/clip.mp4", b"1");
        let taken = d.file("out/clip-part2.mp4", b"someone else's");
        let (second, empty) = (d.file("run/rec-seg2.mp4", b"2"), d.file("run/rec-seg3.mp4", b""));
        let kept = keep_beside(&[first.clone(), second.clone(), empty], &first);
        assert_eq!(kept.len(), 2);
        assert_eq!(kept[0], first);
        assert_eq!(kept[1].parent(), first.parent());
        assert_eq!(std::fs::read(&kept[1]).unwrap(), b"2");
        assert_eq!(std::fs::read(&taken).unwrap(), b"someone else's");
        assert!(!second.exists());
    }
}
