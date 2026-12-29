//! Captare's media engine, in place of FFmpeg.
//!
//! The containers, filters and the AAC encoder are ports of the parts of FFmpeg
//! (<https://ffmpeg.org>, LGPL-2.1-or-later / GPL-2.0-or-later) that Captare used, rewritten in
//! Rust; each module names the FFmpeg files it follows. Captare is GPL-3.0-or-later, which both
//! licences allow. See `NOTICE` in this crate.

pub mod types;

pub mod audio;
pub mod avc;
pub mod colour;
pub mod hevc;
pub mod demux;
#[cfg(feature = "platform")]
mod fields;
pub mod filter;
pub mod gif;
pub mod mux;
pub mod remux;
pub mod soundmux;
pub mod jpeg2000;

#[cfg(feature = "platform")]
pub mod lossless;
#[cfg(feature = "platform")]
pub mod animate;
#[cfg(feature = "platform")]
pub mod still;

#[cfg(all(windows, feature = "platform"))]
pub mod win;

#[cfg(all(target_os = "linux", feature = "platform"))]
pub mod linux;

#[cfg(all(any(windows, target_os = "linux"), feature = "platform"))]
pub mod decode;
#[cfg(all(any(windows, target_os = "linux"), feature = "platform"))]
pub mod stuck;
#[cfg(all(any(windows, target_os = "linux"), feature = "platform"))]
pub mod stream_sound;
#[cfg(all(any(windows, target_os = "linux"), feature = "worker"))]
mod mpeg12;
#[cfg(all(any(windows, target_os = "linux"), feature = "worker"))]
mod mpeg4;
#[cfg(all(any(windows, target_os = "linux"), feature = "worker"))]
mod soft;
#[cfg(all(any(windows, target_os = "linux"), feature = "worker"))]
pub mod camera;
#[cfg(all(windows, feature = "worker"))]
pub mod capture;
#[cfg(feature = "worker")]
pub mod encode;
#[cfg(feature = "worker")]
pub mod convert;
#[cfg(all(any(windows, target_os = "linux"), feature = "platform"))]
pub mod play;
#[cfg(feature = "worker")]
pub mod record;
#[cfg(all(test, feature = "worker"))]
mod x264_banner;

#[cfg(all(target_os = "linux", feature = "fuzzing"))]
pub mod fuzzing;

pub use types::*;
