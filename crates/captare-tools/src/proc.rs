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

/// Locate an executable: paths containing a separator are checked directly, bare
/// names are searched by [`captare_core::programs::find`].
pub fn find_executable(name: &str) -> Option<PathBuf> {
    use captare_core::programs;
    if name.is_empty() || name.contains('\0') {
        return None;
    }
    let has_sep = name.contains('/') || (cfg!(windows) && name.contains('\\'));
    if has_sep {
        return programs::candidates(Path::new(name)).into_iter().find(|p| programs::is_executable(p));
    }
    programs::find(name)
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

/// The command line, for the log.
fn command_line(cmd: &Command) -> String {
    let mut s = cmd.get_program().to_string_lossy().into_owned();
    for a in cmd.get_args() {
        let a = a.to_string_lossy();
        s.push(' ');
        if a.is_empty() || a.contains(' ') {
            s.push_str(&format!("\"{a}\""));
        } else {
            s.push_str(&a);
        }
    }
    s
}

/// Run `cmd` with optional stdin data; kill it after `timeout` or when `cancel` is set.
/// `on_stdout_line` (if given) receives stdout lines as they arrive (stdout is then not
/// captured in the result). The arguments are logged: pass nothing private in them.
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
    log::debug!("running {}{}", command_line(&cmd), stdin.as_ref().map(|d| format!(" (with {} bytes of input)", d.len())).unwrap_or_default());
    let mut child: Child = cmd.spawn().with_context(|| format!("failed to start {prog}"))?;

    let writer = stdin.map(|data| {
        let mut si = child.stdin.take().expect("piped stdin");
        std::thread::spawn(move || {
            if let Err(e) = si.write_all(&data) {
                log::debug!("a program didn't take all of its input: {e}");
            }
        })
    });
    let err_h = reader(child.stderr.take().expect("piped stderr"), 1024 * 1024);

    let (line_rx, out_h) = if on_stdout_line.is_some() {
        let (tx, rx) = std::sync::mpsc::channel::<String>();
        let so = child.stdout.take().expect("piped stdout");
        let h = std::thread::spawn(move || {
            use std::io::BufRead;
            // Bytes, not `lines()`: a line that is not UTF-8 must not stop the draining,
            // or the program blocks on a full pipe until the timeout.
            let mut r = std::io::BufReader::new(so);
            let mut buf = Vec::new();
            loop {
                buf.clear();
                match r.read_until(b'\n', &mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {
                        while matches!(buf.last(), Some(b'\n' | b'\r')) {
                            buf.pop();
                        }
                        if tx.send(String::from_utf8_lossy(&buf).into_owned()).is_err() {
                            break;
                        }
                    }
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
                log::info!("{prog} was cancelled after {} ms", start.elapsed().as_millis());
                bail!("{prog} was cancelled");
            }
            log::warn!("{prog} took longer than {} s and was ended", timeout.as_secs());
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
    let out = Output { status, stdout, stderr };
    let ms = start.elapsed().as_millis();
    if out.status.success() {
        log::debug!("{prog} finished ({ms} ms, {} bytes of output)", out.stdout.len());
    } else {
        log::debug!("{prog} ended with {} ({ms} ms): {}", out.status, out.stderr_tail());
    }
    Ok(out)
}

/// Run `cmd` and wait for it at most `wait`; a program still running then (an editor the
/// user works in) is left running, and the answer is `None`. The arguments are the user's
/// own (they can hold passwords or links), so they are not logged.
pub fn run_or_leave(mut cmd: Command, wait: Duration) -> Result<Option<Output>> {
    cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let prog = cmd.get_program().to_string_lossy().into_owned();
    log::debug!("running {prog} with {} arguments", cmd.get_args().count());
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
    log::debug!("{prog} ended with {status} ({} ms)", start.elapsed().as_millis());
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_that_are_not_utf8_keep_the_output_flowing() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("out.bin");
        std::fs::write(&p, b"a\xff\r\nb\nprogress=end\n").unwrap();
        #[cfg(windows)]
        let c = {
            let mut c = tool_command("cmd");
            c.arg("/C").arg("type").arg(&p);
            c
        };
        #[cfg(not(windows))]
        let c = {
            let mut c = tool_command("cat");
            c.arg(&p);
            c
        };
        let got = std::sync::Mutex::new(Vec::<String>::new());
        let cb = |l: &str| got.lock().unwrap().push(l.to_string());
        let out = run(c, None, Duration::from_secs(30), None, Some(&cb)).unwrap();
        assert!(out.status.success());
        assert_eq!(*got.lock().unwrap(), ["a\u{fffd}", "b", "progress=end"]);
    }
}
