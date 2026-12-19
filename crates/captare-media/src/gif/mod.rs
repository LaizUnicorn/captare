//! Animated GIF and APNG export, in place of Captare's FFmpeg commands
//! `-vf fps=N,split[a][b];[a]palettegen=stats_mode=diff[p];[b][p]paletteuse=dither=bayer:bayer_scale=5:diff_mode=rectangle -loop 0 -f gif`
//! and `-plays 0 -f apng`.
//!
//! Follows FFmpeg's libavfilter/vf_palettegen.c, vf_paletteuse.c, palette.c,
//! libavcodec/gif.c, lzwenc.c, pngenc.c and libavformat/gif.c, apngenc.c (each submodule
//! names its own).
//! Rust port of FFmpeg (LGPL-2.1-or-later), see NOTICE.
//!
//! The frames come in already through the fps filter, as BGRA, with pts in a constant time
//! base (1/fps after the fps filter, each frame lasting one tick).

mod apng;
mod encoder;
mod lzw;
mod palette;
mod palettegen;
mod paletteuse;

pub use apng::ApngWriter;
pub use encoder::GifWriter;
pub use palettegen::{PaletteGen, StatsMode};
pub use paletteuse::{DiffMode, Dither, IndexedFrame, PaletteUse};

use crate::types::{Rational, VideoFrame};
use std::io::{Seek, Write};

/// Captare's GIF export: two passes over the same frames (palettegen with `stats_mode=diff`,
/// then paletteuse with Bayer dithering at scale 5 and the rectangle diff mode) into a GIF
/// that loops forever. `source` is called once per pass and must yield the same frames
/// both times; `frame_duration` is each frame's length in `time_base` (1 after the fps
/// filter), which sets the last frame's delay.
pub fn encode_gif<W, I, F>(out: W, width: u32, height: u32, time_base: Rational, frame_duration: i64, mut source: F) -> anyhow::Result<W>
where
    W: Write,
    I: Iterator<Item = anyhow::Result<VideoFrame>>,
    F: FnMut() -> anyhow::Result<I>,
{
    let mut gen_ = PaletteGen::new(StatsMode::Diff);
    for f in source()? {
        let f = f?;
        anyhow::ensure!(f.width == width && f.height == height, "frame size {}x{} in a {width}x{height} GIF", f.width, f.height);
        gen_.add_frame(&f);
    }
    let pal = gen_.palette().ok_or_else(|| anyhow::anyhow!("GIF without frames"))?;
    drop(gen_);
    let mut user = PaletteUse::new(pal, Dither::Bayer, 5, DiffMode::Rectangle);
    let mut gif = GifWriter::new(out, width, height, 0)?;
    for f in source()? {
        let f = f?;
        anyhow::ensure!(f.width == width && f.height == height, "frame size {}x{} in a {width}x{height} GIF", f.width, f.height);
        let indexed = user.map(&f);
        gif.write_frame(&indexed, user.palette(), f.pts, frame_duration, time_base)?;
    }
    gif.finish()
}

/// Captare's APNG export (`-plays 0`): every frame, looping forever.
pub fn encode_apng<W, I>(out: W, width: u32, height: u32, time_base: Rational, frame_duration: i64, frames: I) -> anyhow::Result<W>
where
    W: Write + Seek,
    I: IntoIterator<Item = anyhow::Result<VideoFrame>>,
{
    let mut w = ApngWriter::new(out, width, height, 0)?;
    for f in frames {
        let f = f?;
        w.write_frame(&f, f.pts, frame_duration, time_base)?;
    }
    w.finish()
}

#[cfg(test)]
mod tests;
