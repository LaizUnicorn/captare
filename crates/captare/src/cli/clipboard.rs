//! Clipboard for the command line. On Wayland and X11 the clipboard owner serves the
//! data itself, so a process that exits right after copying would take the data with
//! it. Copies are therefore handed to a small detached helper (`captare
//! __clipboard-serve`, like `wl-copy`) that keeps serving until something else is
//! copied. The data goes to it over a pipe, never through arguments or files.

use std::io::{BufRead, BufReader, Read, Write};
use std::process::Stdio;
use std::time::Duration;

use anyhow::{Context, bail};
use captare_capture::clipboard::Payload;

/// Largest payload the helper accepts (same as the clipboard's image limit).
const MAX: u64 = captare_capture::clipboard::MAX_IMAGE as u64;

/// The helper's command-line name; not a documented subcommand (it is never offered by
/// completion or help), handled before argument parsing.
pub const HELPER: &str = "__clipboard-serve";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Text,
    Png,
}

/// `captare __clipboard-serve --kind text|png`
pub fn helper_main(args: &[std::ffi::OsString]) -> anyhow::Result<()> {
    let kind = match args.iter().map(|a| a.to_str()).collect::<Vec<_>>()[..] {
        [Some("--kind"), Some("text")] => Kind::Text,
        [Some("--kind"), Some("png")] => Kind::Png,
        _ => bail!("usage: captare {HELPER} --kind text|png"),
    };
    serve(kind)
}

/// Put `payload` on the clipboard and return once it is there.
pub fn copy(payload: Payload) -> anyhow::Result<()> {
    let (kind, bytes) = match payload {
        Payload::Text(t) => ("text", t.into_bytes()),
        Payload::ImagePng(p) => ("png", p),
    };
    let exe = std::env::current_exe().context("locating the captare executable")?;
    let mut c = std::process::Command::new(exe);
    c.args([HELPER, "--kind", kind]).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        c.process_group(0);
    }
    let mut child = c.spawn().context("starting the clipboard helper")?;
    let write_err = {
        let mut stdin = child.stdin.take().context("clipboard helper stdin")?;
        stdin.write_all(&bytes).err()
    };
    let stdout = child.stdout.take().context("clipboard helper stdout")?;
    // Wait (bounded) for "ok": the clipboard is ours once the helper says so.
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut line = String::new();
        let r = BufReader::new(stdout).take(64).read_line(&mut line).map(|_| line);
        let _ = tx.send(r);
    });
    match rx.recv_timeout(Duration::from_secs(10)) {
        Ok(Ok(l)) if l.trim() == "ok" => {
            if let Some(e) = write_err {
                return Err(e).context("sending data to the clipboard helper");
            }
            log::info!("copied to the clipboard: {kind}, {} bytes", bytes.len());
            Ok(())
        }
        Ok(Ok(l)) if !l.trim().is_empty() => bail!("clipboard: {}", l.trim()),
        Ok(_) => {
            if let Some(e) = write_err {
                return Err(e).context("sending data to the clipboard helper");
            }
            let status = child.wait().ok();
            bail!("the clipboard helper failed{}", status.map(|s| format!(" ({s})")).unwrap_or_default())
        }
        Err(_) => {
            let _ = child.kill();
            let _ = child.wait();
            bail!("timed out setting the clipboard")
        }
    }
}

/// The helper: read the data, take the clipboard, say "ok", serve until replaced.
pub fn serve(kind: Kind) -> anyhow::Result<()> {
    let mut buf = Vec::new();
    std::io::stdin().lock().take(MAX + 1).read_to_end(&mut buf)?;
    if buf.len() as u64 > MAX {
        println!("data too large");
        bail!("clipboard data too large");
    }
    let payload = match kind {
        Kind::Text => Payload::Text(String::from_utf8(buf).context("clipboard text is not UTF-8")?),
        Kind::Png => Payload::ImagePng(buf),
    };
    let r = captare_capture::clipboard::serve_blocking(payload, || {
        let mut o = std::io::stdout().lock();
        let _ = o.write_all(b"ok\n").and_then(|_| o.flush());
    });
    if let Err(e) = &r {
        // The parent may still be waiting for a line; ignore broken pipe once detached.
        let mut o = std::io::stdout().lock();
        let _ = writeln!(o, "{e:#}").and_then(|_| o.flush());
    }
    r
}
