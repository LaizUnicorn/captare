//! The video filters Captare used from FFmpeg: `scale` / pixel format conversion
//! (libswscale) and `fps` (libavfilter/vf_fps.c).
//!
//! Rust port of FFmpeg (LGPL-2.1-or-later), see NOTICE.

pub mod fps;
pub mod scale;

#[cfg(test)]
pub(crate) mod reftool;
