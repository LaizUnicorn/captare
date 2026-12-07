//! Safe subprocess execution: explicit argv (never a shell), capped output, timeouts.

use std::ffi::OsStr;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};

/// Default cap on captured stdout/stderr.
pub const MAX_OUTPUT: usize = 64 * 1024 * 1024;

/// Extra install locations searched after `$PATH` for well-known tools.
fn extra_dirs() -> Vec<PathBuf> {
    #[cfg(windows)]
    {
        let mut v = Vec::new();
        for var in ["ProgramFiles", "ProgramFiles(x86)"] {
            if let Some(pf) = std::env::var_os(var) {
                let pf = PathBuf::from(pf);
                v.push(pf.join("Tesseract-OCR"));
                v.push(pf.join("ffmpeg").join("bin"));
            }
        }
        v.push(PathBuf::from(r"C:\Program Files\Tesseract-OCR"));
        // No `C:\ffmpeg\bin`: any local user may create folders in `C:\`, so a binary
        // planted there would run as whoever starts Captare.
        v
    }
    #[cfg(target_os = "macos")]
    {
        vec![PathBuf::from("/opt/homebrew/bin"), PathBuf::from("/usr/local/bin"), PathBuf::from("/opt/local/bin")]
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        vec![PathBuf::from("/usr/local/bin"), PathBuf::from("/usr/bin")]
    }
}

fn is_executable(p: &Path) -> bool {
    let Ok(m) = std::fs::metadata(p) else { return false };
    if !m.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        m.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

/// Candidate file names for `base` (on Windows, every `PATHEXT` extension).
fn candidates(base: &Path) -> Vec<PathBuf> {
    #[cfg(windows)]
    {
        if base.extension().is_some() {
            return vec![base.to_path_buf()];
        }
        let exts = std::env::var("PATHEXT").unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".into());
        exts.split(';')
            .filter(|e| !e.is_empty())
            .map(|e| {
                let mut s = base.as_os_str().to_owned();
                s.push(e);
                PathBuf::from(s)
            })
            .collect()
    }
    #[cfg(not(windows))]
    {
        vec![base.to_path_buf()]
    }
}

/// Locate an executable: paths containing a separator are checked directly, bare
/// names are searched in `$PATH` (honouring `PATHEXT` on Windows) and then in the
/// usual per-OS install locations. Relative `$PATH` entries are ignored.
pub fn find_executable(name: &str) -> Option<PathBuf> {
    if name.is_empty() || name.contains('\0') {
        return None;
    }
    let has_sep = name.contains('/') || (cfg!(windows) && name.contains('\\'));
    if has_sep {
        return candidates(Path::new(name)).into_iter().find(|p| is_executable(p));
    }
    let default_path = if cfg!(windows) { "" } else { "/usr/local/bin:/usr/bin:/bin" };
    let path = std::env::var_os("PATH").unwrap_or_else(|| default_path.into());
    std::env::split_paths(&path)
        .chain(extra_dirs())
        .filter(|d| d.is_absolute())
        .flat_map(|d| candidates(&d.join(name)))
        .find(|p| is_executable(p))
}

pub fn has(name: &str) -> bool {
    find_executable(name).is_some()
}

/// Ensure `p` is an existing regular file (symlinks to regular files are allowed).
pub fn require_file(p: &Path) -> Result<()> {
    let m = std::fs::metadata(p).with_context(|| format!("cannot access {}", p.display()))?;
    if !m.is_file() {
        bail!("{} is not a regular file", p.display());
    }
    Ok(())
}

/// Make a fresh private (0700) scratch directory under the runtime dir.
pub fn private_scratch_dir() -> Result<PathBuf> {
    let base = captare_core::paths::runtime_dir();
    captare_core::fsutil::ensure_private_dir(&base)?;
    let dir = base.join(format!("tool-{}", uuid::Uuid::new_v4().simple()));
    std::fs::create_dir(&dir).with_context(|| format!("create {}", dir.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(dir)
}

pub struct Output {
    pub status: std::process::ExitStatus,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

impl Output {
    pub fn stderr_tail(&self) -> String {
        let s = String::from_utf8_lossy(&self.stderr);
        let lines: Vec<&str> = s.lines().rev().take(6).collect();
        lines.into_iter().rev().collect::<Vec<_>>().join("\n")
    }
}

fn reader<R: Read + Send + 'static>(mut r: R, cap: usize) -> JoinHandle<Vec<u8>> {
    std::thread::spawn(move || {
        let mut out = Vec::new();
        let mut buf = [0u8; 16 * 1024];
        loop {
            match r.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    // Keep draining past the cap so the child never blocks on a full pipe.
                    let room = cap.saturating_sub(out.len());
                    out.extend_from_slice(&buf[..n.min(room)]);
                }
            }
        }
        out
    })
}

/// Run `cmd` with optional stdin data; kill it after `timeout` or when `cancel` is set.
/// `on_stdout_line` (if given) receives stdout lines as they arrive (stdout is then not
/// captured in the result).
pub fn run(
    mut cmd: Command,
    stdin: Option<Vec<u8>>,
    timeout: Duration,
    cancel: Option<&AtomicBool>,
    on_stdout_line: Option<&dyn Fn(&str)>,
) -> Result<Output> {
    cmd.stdin(if stdin.is_some() { Stdio::piped() } else { Stdio::null() })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let prog = cmd.get_program().to_string_lossy().into_owned();
    let mut child: Child = cmd.spawn().with_context(|| format!("failed to start {prog}"))?;

    let writer = stdin.map(|data| {
        let mut si = child.stdin.take().expect("piped stdin");
        std::thread::spawn(move || {
            let _ = si.write_all(&data);
        })
    });
    let err_h = reader(child.stderr.take().expect("piped stderr"), 1024 * 1024);

    let (line_rx, out_h) = if on_stdout_line.is_some() {
        let (tx, rx) = std::sync::mpsc::channel::<String>();
        let so = child.stdout.take().expect("piped stdout");
        let h = std::thread::spawn(move || {
            use std::io::BufRead;
            for line in std::io::BufReader::new(so).lines() {
                match line {
                    Ok(l) => {
                        if tx.send(l).is_err() {
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
            Vec::new()
        });
        (Some(rx), h)
    } else {
        (None, reader(child.stdout.take().expect("piped stdout"), MAX_OUTPUT))
    };

    let start = Instant::now();
    let status = loop {
        if let (Some(rx), Some(cb)) = (&line_rx, on_stdout_line) {
            while let Ok(l) = rx.try_recv() {
                cb(&l);
            }
        }
        if let Some(st) = child.try_wait()? {
            break st;
        }
        let cancelled = cancel.map(|c| c.load(Ordering::Relaxed)).unwrap_or(false);
        if cancelled || start.elapsed() > timeout {
            let _ = child.kill();
            let _ = child.wait();
            if cancelled {
                bail!("{prog} was cancelled");
            }
            bail!("{prog} timed out after {}s", timeout.as_secs());
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    if let Some(w) = writer {
        let _ = w.join();
    }
    let stdout = out_h.join().unwrap_or_default();
    if let (Some(rx), Some(cb)) = (&line_rx, on_stdout_line) {
        while let Ok(l) = rx.try_recv() {
            cb(&l);
        }
    }
    let stderr = err_h.join().unwrap_or_default();
    Ok(Output { status, stdout, stderr })
}

/// Run `cmd` and wait for it at most `wait`; a program still running then (an editor the
/// user works in) is left running, and the answer is `None`.
pub fn run_or_leave(mut cmd: Command, wait: Duration) -> Result<Option<Output>> {
    cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let prog = cmd.get_program().to_string_lossy().into_owned();
    let mut child: Child = cmd.spawn().with_context(|| format!("failed to start {prog}"))?;
    // These keep reading for as long as the program runs, so it never blocks on a full pipe.
    let out_h = reader(child.stdout.take().expect("piped stdout"), 1024 * 1024);
    let err_h = reader(child.stderr.take().expect("piped stderr"), 1024 * 1024);
    let start = Instant::now();
    let status = loop {
        if let Some(st) = child.try_wait()? {
            break st;
        }
        if start.elapsed() > wait {
            log::info!("{prog} is still running after {}s; not waiting for it any longer", wait.as_secs());
            // Collect its exit status, so it doesn't stay a zombie on Unix.
            std::thread::spawn(move || child.wait());
            return Ok(None);
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    // A program it started may hold the pipes open long after it: don't wait for that.
    let end = Instant::now() + Duration::from_secs(1);
    let finish = |h: JoinHandle<Vec<u8>>| {
        while !h.is_finished() && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(5));
        }
        if h.is_finished() { h.join().unwrap_or_default() } else { Vec::new() }
    };
    let (stdout, stderr) = (finish(out_h), finish(err_h));
    Ok(Some(Output { status, stdout, stderr }))
}

/// Environment variables passed to user-configured programs.
#[cfg(windows)]
pub const SAFE_ENV: &[&str] = &["SystemRoot", "PATH", "PATHEXT", "USERPROFILE", "APPDATA", "LOCALAPPDATA", "TEMP", "TMP"];
#[cfg(target_os = "macos")]
pub const SAFE_ENV: &[&str] = &["PATH", "HOME", "LANG", "LC_ALL", "TMPDIR", "USER"];
#[cfg(not(any(windows, target_os = "macos")))]
pub const SAFE_ENV: &[&str] = &[
    "PATH",
    "HOME",
    "LANG",
    "LC_ALL",
    "XDG_RUNTIME_DIR",
    "WAYLAND_DISPLAY",
    "DISPLAY",
    "DBUS_SESSION_BUS_ADDRESS",
];

/// Build a command with a cleared environment containing only [`SAFE_ENV`].
pub fn minimal_command(program: impl AsRef<OsStr>) -> Command {
    let mut c = Command::new(program);
    c.env_clear();
    for k in SAFE_ENV {
        if let Some(v) = std::env::var_os(k) {
            c.env(k, v);
        }
    }
    #[cfg(unix)]
    if std::env::var_os("PATH").is_none() {
        c.env("PATH", "/usr/local/bin:/usr/bin:/bin");
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        c.creation_flags(CREATE_NO_WINDOW);
    }
    c
}

/// Hide the console window for helper tools on Windows; no-op elsewhere.
pub fn tool_command(program: impl AsRef<OsStr>) -> Command {
    #[allow(unused_mut)]
    let mut c = Command::new(program);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(0x0800_0000);
    }
    c
}
