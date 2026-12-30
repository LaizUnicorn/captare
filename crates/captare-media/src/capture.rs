//! Recording the screen on Windows, as Captare's ffmpeg command did with
//! `-f lavfi -i ddagrab=...` or `-f gdigrab`, at the constant rate of [`crate::cfr`].
//!
//! Follows libavfilter/vsrc_ddagrab.c and libavdevice/gdigrab.c.
//!
//! Rust port of FFmpeg (LGPL-2.1-or-later), see NOTICE.

use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};

use crate::cfr::{Reopening, Screen, TRY_AGAIN};
use crate::record::Output;

/// Where the pictures come from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source {
    /// Desktop Duplication of output `output` of the first graphics adapter; the rectangle
    /// is in that output's pixels.
    Dda { output: u32, x: i32, y: i32, w: u32, h: u32 },
    /// GDI; the rectangle in virtual-screen pixels.
    Gdi { x: i32, y: i32, w: u32, h: u32 },
    /// GDI again, of a window wherever it is moved (its handle). The pictures keep the size it
    /// had at first.
    Window { hwnd: isize, w: u32, h: u32 },
    /// Black pictures: only the sound is recorded.
    Blank { w: u32, h: u32 },
}

impl Source {
    pub fn size(&self) -> (u32, u32) {
        match *self {
            Source::Dda { w, h, .. } | Source::Gdi { w, h, .. } | Source::Window { w, h, .. } | Source::Blank { w, h } => (w, h),
        }
    }
}

enum Grabber {
    Dda(crate::win::dda::Dda),
    Gdi(crate::win::gdi::Gdi),
    Window(crate::win::gdi::Gdi, isize),
    Blank(usize),
}

impl Grabber {
    fn open(s: &Source, cursor: bool) -> Result<Grabber> {
        Ok(match *s {
            Source::Dda { output, x, y, w, h } => Grabber::Dda(crate::win::dda::Dda::new(output, crate::win::dda::Area { x, y, w, h }, cursor)?),
            Source::Gdi { x, y, w, h } => Grabber::Gdi(crate::win::gdi::Gdi::new(x, y, w, h, cursor)?),
            Source::Window { hwnd, w, h } => {
                let (x, y) = crate::win::gdi::window_place(hwnd).ok_or_else(|| anyhow::anyhow!("the window is gone"))?;
                Grabber::Window(crate::win::gdi::Gdi::new(x, y, w, h, cursor)?, hwnd)
            }
            Source::Blank { w, h } => Grabber::Blank(w as usize * h as usize * 4),
        })
    }
}

impl Screen for Grabber {
    fn grab(&mut self, buf: &mut Vec<u8>, first: bool) -> Result<()> {
        match self {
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
                // Opened again, it has no picture at first: the last one stays.
                if d.has_frame() && (changed || first) {
                    d.read(buf)?;
                }
                Ok(())
            }
            Grabber::Gdi(g) => g.grab(buf),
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

/// Record `source` into `out` until `stop` is set; gives what [`Output::record`] gives, so
/// the number of pictures is known also when an error ended the recording early. The source
/// is opened before anything is written, so a source that cannot be recorded fails at once
/// (Captare then tries the next way of recording). `on_start` is called at the first
/// picture's time. A screen that can't be captured later is waited for ([`Reopening`]).
pub fn record(source: &Source, cursor: bool, out: Output, stop: &AtomicBool, on_start: &mut dyn FnMut()) -> Result<(u64, Option<anyhow::Error>)> {
    let mut monitor = None;
    let screen = Reopening::new(|| Grabber::open(&same_monitor(source, &mut monitor)?, cursor), TRY_AGAIN);
    out.record(screen, stop, &mut |_| on_start())
}

/// `source` with the number its monitor has now. Windows numbers the monitors anew when one
/// comes or goes, and a screen opened again must not be another one. `name`: the monitor's,
/// kept from the first call.
fn same_monitor(source: &Source, name: &mut Option<[u16; 32]>) -> Result<Source> {
    let mut source = source.clone();
    if let Source::Dda { output, .. } = &mut source {
        match name {
            Some(name) => *output = crate::win::dda::output_named(name).context("the monitor is gone")?,
            None => *name = Some(crate::win::dda::output_name(*output)?),
        }
    }
    Ok(source)
}

/// Whether the graphics card's encoder works here: three black 256x256 pictures, as
/// Captare's test encode did (`-f lavfi -i color=black:s=256x256:r=30 -frames:v 3`).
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
