//! The webcam, shown in a small window while recording. Its pictures come from Captare's media
//! helper.
//!
//! Every use of a camera goes through here, and only while it is allowed: with "Block the
//! Webcam" switched on nothing is opened, nor even looked for, and one in use is let go.

use std::io::Read;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result, bail};

use crate::record::{end_child_with_us, media, no_window};

/// Until the settings are read nothing may use a camera.
static STATE: Mutex<State> = Mutex::new(State { blocked: true, running: Vec::new() });

struct State {
    blocked: bool,
    running: Vec<Arc<Mutex<Child>>>,
}

fn state() -> std::sync::MutexGuard<'static, State> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

fn end(c: &Mutex<Child>) {
    let mut c = c.lock().unwrap_or_else(|e| e.into_inner());
    let _ = c.kill();
    let _ = c.wait();
}

/// Block every use of a camera, or allow it. Blocking ends what uses one now.
pub fn set_blocked(blocked: bool) {
    let mut s = state();
    if s.blocked != blocked {
        log::info!("the webcam is {}", if blocked { "blocked" } else { "allowed" });
    }
    s.blocked = blocked;
    if blocked {
        s.running.drain(..).for_each(|c| end(&c));
    }
}

pub fn blocked() -> bool {
    state().blocked
}

/// A camera, by what the system knows it by and its name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Camera {
    pub id: String,
    pub name: String,
}

const BLOCKED: &str = "the webcam is blocked in Captare's settings";

/// The cameras there are now.
pub fn list() -> Result<Vec<Camera>> {
    // Before the helper is looked for, and again below once nothing can change it.
    if blocked() {
        bail!(BLOCKED);
    }
    let mut c = Command::new(media()?);
    c.arg("cameras").stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    no_window(&mut c);
    // Held while starting so `set_blocked(true)` cancels an in-flight enumeration too.
    let mut s = state();
    if s.blocked {
        bail!(BLOCKED);
    }
    let mut child = c.spawn().context("starting captare-media")?;
    let (stdout, stderr) = (child.stdout.take(), child.stderr.take());
    let child = Arc::new(Mutex::new(child));
    s.running.push(child.clone());
    drop(s);
    let read_all = |r: Option<Box<dyn Read + Send>>| {
        r.map(|mut r| {
            std::thread::spawn(move || {
                let mut b = Vec::new();
                let _ = r.by_ref().take(1 << 20).read_to_end(&mut b);
                b
            })
        })
    };
    let out_t = read_all(stdout.map(|s| Box::new(s) as Box<dyn Read + Send>));
    let err_t = read_all(stderr.map(|s| Box::new(s) as Box<dyn Read + Send>));
    let status = loop {
        match child.lock().unwrap_or_else(|e| e.into_inner()).try_wait() {
            Ok(Some(st)) => break Ok(st),
            Ok(None) => std::thread::sleep(std::time::Duration::from_millis(15)),
            Err(e) => break Err(e),
        }
    };
    state().running.retain(|p| !Arc::ptr_eq(p, &child));
    let out = out_t.and_then(|t| t.join().ok()).unwrap_or_default();
    let err = err_t.and_then(|t| t.join().ok()).unwrap_or_default();
    if blocked() {
        bail!(BLOCKED);
    }
    let status = status.context("waiting for captare-media")?;
    if !status.success() {
        bail!("{}", said(&err));
    }
    Ok(String::from_utf8_lossy(&out).lines().filter_map(|l| l.split_once('\t')).map(|(id, name)| Camera { id: id.into(), name: name.into() }).collect())
}

/// The last thing the helper said.
fn said(b: &[u8]) -> String {
    let text = String::from_utf8_lossy(b);
    text.lines().rev().map(|l| l.trim().trim_start_matches("captare-media: ")).find(|l| !l.is_empty()).unwrap_or("the webcam stopped").to_string()
}

/// A camera in use; dropping it lets the camera go.
pub struct Webcam {
    child: Arc<Mutex<Child>>,
    out: std::process::ChildStdout,
    /// The end of what the helper said.
    messages: Option<std::thread::JoinHandle<Vec<u8>>>,
}

impl Webcam {
    /// Open the camera `id` (empty: the first one) for pictures about `width` wide.
    pub fn open(id: &str, width: u32) -> Result<Webcam> {
        if blocked() {
            bail!(BLOCKED);
        }
        let mut c = Command::new(media()?);
        c.args(["camera", "--width", &width.to_string()]);
        if !id.is_empty() {
            c.args(["--device", id]);
        }
        c.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
        no_window(&mut c);
        // Held while it starts: blocking meanwhile waits, and then ends it.
        let mut s = state();
        if s.blocked {
            bail!(BLOCKED);
        }
        let mut child = end_child_with_us(c).context("starting captare-media")?;
        let (out, err) = (child.stdout.take().context("no output from captare-media")?, child.stderr.take());
        let child = Arc::new(Mutex::new(child));
        s.running.push(child.clone());
        drop(s);
        let messages = err.and_then(|mut e| {
            let read = move || {
                let mut b = Vec::new();
                let _ = e.by_ref().take(1 << 16).read_to_end(&mut b);
                let _ = std::io::copy(&mut e, &mut std::io::sink());
                b
            };
            std::thread::Builder::new().name("captare-webcam-log".into()).spawn(read).ok()
        });
        Ok(Webcam { child, out, messages })
    }

    /// Lets the camera go from another thread, which ends [`Webcam::picture`].
    pub fn stopper(&self) -> impl Fn() + Send + Sync + 'static {
        let child = self.child.clone();
        move || end(&child)
    }

    /// Wait for the next picture: its size and BGRA pixels. An error once the camera is gone.
    pub fn picture(&mut self) -> Result<(u32, u32, Vec<u8>)> {
        let mut head = [0u8; 8];
        if self.out.read_exact(&mut head).is_err() {
            end(&self.child);
            bail!("{}", said(&self.messages.take().and_then(|m| m.join().ok()).unwrap_or_default()));
        }
        let (w, h) = size_of(&head)?;
        let mut px = vec![0; w as usize * h as usize * 4];
        self.out.read_exact(&mut px).context("the webcam stopped")?;
        Ok((w, h, px))
    }
}

fn size_of(head: &[u8; 8]) -> Result<(u32, u32)> {
    let [w, h] = [0, 4].map(|i| u32::from_le_bytes([head[i], head[i + 1], head[i + 2], head[i + 3]]));
    if !(1..=8192).contains(&w) || !(1..=8192).contains(&h) {
        bail!("the webcam gave a picture of {w}x{h}");
    }
    Ok((w, h))
}

impl Drop for Webcam {
    fn drop(&mut self) {
        end(&self.child);
        state().running.retain(|c| !Arc::ptr_eq(c, &self.child));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nothing_uses_a_camera_until_it_is_allowed() {
        // The state a start begins with: the helper isn't even run.
        assert!(blocked());
        assert_eq!(list().unwrap_err().to_string(), BLOCKED);
        assert_eq!(Webcam::open("", 320).err().map(|e| e.to_string()).as_deref().filter(|e| !e.contains("captare-media")), Some(BLOCKED));
    }

    #[test]
    fn what_the_helper_says() {
        assert_eq!(said(b"captare-media: first\ncaptare-media: the camera was not found\n\n"), "the camera was not found");
        assert_eq!(said(b""), "the webcam stopped");
        assert_eq!(size_of(&[0x80, 2, 0, 0, 0xe0, 1, 0, 0]).unwrap(), (640, 480));
        assert!(size_of(&[0; 8]).is_err() && size_of(&[255; 8]).is_err());
    }
}
