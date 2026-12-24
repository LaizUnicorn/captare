//! Recording the screen at a constant frame rate, as Captare's ffmpeg command did with
//! `-f lavfi -i ddagrab=...` or `-f gdigrab`, then constant-rate output sync (VSYNC_CFR):
//! one picture per tick of the clock from the start; a tick the recorder had no time for is
//! filled with the last picture, so the file always lasts as long as the recording did.
//!
//! Follows libavfilter/vsrc_ddagrab.c, libavdevice/gdigrab.c and fftools/ffmpeg_filter.c
//! (`video_sync_process`).
//!
//! Rust port of FFmpeg (LGPL-2.1-or-later), see NOTICE.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Result, bail};

use crate::record::Output;

/// Where the pictures come from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source {
    /// Desktop Duplication of output `output` of the first graphics adapter; the rectangle
    /// is in that output's pixels.
    #[cfg(windows)]
    Dda { output: u32, x: i32, y: i32, w: u32, h: u32 },
    /// GDI; the rectangle in virtual-screen pixels.
    #[cfg(windows)]
    Gdi { x: i32, y: i32, w: u32, h: u32 },
    /// GDI again, of a window wherever it is moved (its handle). The pictures keep the size it
    /// had at first.
    #[cfg(windows)]
    Window { hwnd: isize, w: u32, h: u32 },
    /// Black pictures: only the sound is recorded.
    Blank { w: u32, h: u32 },
}

impl Source {
    pub fn size(&self) -> (u32, u32) {
        match *self {
            #[cfg(windows)]
            Source::Dda { w, h, .. } | Source::Gdi { w, h, .. } | Source::Window { w, h, .. } => (w, h),
            Source::Blank { w, h } => (w, h),
        }
    }
}

enum Grabber {
    #[cfg(windows)]
    Dda(crate::win::dda::Dda),
    #[cfg(windows)]
    Gdi(crate::win::gdi::Gdi),
    #[cfg(windows)]
    Window(crate::win::gdi::Gdi, isize),
    Blank(usize),
}

impl Grabber {
    fn open(s: &Source, cursor: bool) -> Result<Grabber> {
        Ok(match *s {
            #[cfg(windows)]
            Source::Dda { output, x, y, w, h } => Grabber::Dda(crate::win::dda::Dda::new(output, crate::win::dda::Area { x, y, w, h }, cursor)?),
            #[cfg(windows)]
            Source::Gdi { x, y, w, h } => Grabber::Gdi(crate::win::gdi::Gdi::new(x, y, w, h, cursor)?),
            #[cfg(windows)]
            Source::Window { hwnd, w, h } => {
                let (x, y) = crate::win::gdi::window_place(hwnd).ok_or_else(|| anyhow::anyhow!("the window is gone"))?;
                Grabber::Window(crate::win::gdi::Gdi::new(x, y, w, h, cursor)?, hwnd)
            }
            Source::Blank { w, h } => Grabber::Blank(w as usize * h as usize * 4),
        })
    }

    /// The picture now, into `buf`. `first`: wait for the first desktop picture.
    fn grab(&mut self, buf: &mut Vec<u8>, first: bool) -> Result<()> {
        match self {
            #[cfg(windows)]
            Grabber::Dda(d) => {
                // Desktop Duplication gives a picture only when something changed; the first
                // comes at once after it starts (ddagrab waits for it too).
                // ddagrab's probe waits for a picture (pointer-only updates don't count); here
                // up to 2 s, then this way of recording fails and Captare tries the next.
                let mut changed = d.acquire(if first { 100 } else { 0 })? == crate::win::dda::Acquired::New;
                let t = Instant::now();
                while first && !d.has_frame() && t.elapsed() < Duration::from_secs(2) {
                    changed |= d.acquire(100)? == crate::win::dda::Acquired::New;
                }
                if first && !d.has_frame() {
                    bail!("Desktop Duplication gave no picture (is the screen off?)");
                }
                if changed || first || buf.is_empty() {
                    d.read(buf)?;
                }
                Ok(())
            }
            #[cfg(windows)]
            Grabber::Gdi(g) => g.grab(buf),
            #[cfg(windows)]
            Grabber::Window(g, hwnd) => {
                // Closed or minimized: the last picture stays.
                if let Some((x, y)) = crate::win::gdi::window_place(*hwnd) {
                    g.move_to(x, y);
                    g.grab(buf)?;
                }
                Ok(())
            }
            Grabber::Blank(n) => {
                if first {
                    buf.clear();
                    buf.extend([0, 0, 0, 255].iter().cycle().take(*n));
                }
                Ok(())
            }
        }
    }
}

/// Record `source` into `out` at `fps` until `stop` is set; gives the number of pictures.
/// The source is opened before anything is written, so a source that cannot be recorded
/// fails at once (Captare then tries the next way of recording). `on_start` is called at the
/// first picture's time.
pub fn record(source: &Source, cursor: bool, fps: u32, mut out: Output, stop: &AtomicBool, on_start: &mut dyn FnMut()) -> Result<u64> {
    if fps == 0 || fps > 240 {
        bail!("{fps} frames a second is not possible");
    }
    let mut g = Grabber::open(source, cursor)?;
    let mut buf = Vec::new();
    g.grab(&mut buf, true)?;
    let period = Duration::from_secs_f64(1.0 / fps as f64);
    let start = Instant::now();
    on_start();
    let mut k: u64 = 0;
    while !stop.load(Ordering::Relaxed) {
        let due = start + period.mul_f64(k as f64);
        let now = Instant::now();
        if due > now {
            std::thread::sleep(due - now);
        }
        if k > 0 {
            g.grab(&mut buf, false)?;
        }
        // Ticks that went by while the last picture was being made are filled with this one
        // (what VSYNC_CFR does with ffmpeg's late frames).
        let behind = (Instant::now().saturating_duration_since(start).as_secs_f64() * fps as f64).floor() as u64;
        let upto = behind.max(k);
        for pts in k..=upto {
            out.write(&buf, pts as i64)?;
        }
        if upto > k {
            log::debug!("{} pictures repeated: the recorder fell behind", upto - k);
        }
        k = upto + 1;
    }
    out.finish()
}

/// Whether the graphics card's encoder works here: three black 256x256 pictures, as
/// Captare's test encode did (`-f lavfi -i color=black:s=256x256:r=30 -frames:v 3`).
#[cfg(windows)]
pub fn test_encoder(vendor: crate::win::mft::Vendor, hevc: bool) -> Result<()> {
    use crate::encode::{Container, Encoder, Kind, Settings};
    let s = Settings { kind: Kind::Hardware(vendor), width: 256, height: 256, fps: 30, quality: 23, preset: String::new(), realtime: true, cpu_used: 0, gop: Some(60), container: Container::Mp4 };
    let mut e = if hevc { Encoder::new_hevc(&s)? } else { Encoder::new(&s)? };
    let (y, uv) = (vec![16u8; 256 * 256], vec![128u8; 256 * 128]);
    let mut n = 0;
    for pts in 0..3 {
        n += e.encode(&[&y, &uv], &[256, 256], pts)?.len();
    }
    n += e.finish()?.len();
    if n == 0 {
        bail!("the encoder gave nothing");
    }
    Ok(())
}
