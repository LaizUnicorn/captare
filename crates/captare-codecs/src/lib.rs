//! Safe wrappers around the codec libraries in third_party/codecs, linked statically.

pub mod dav1d;
pub mod de265;
pub mod lame;
pub mod opus;
mod picture;
pub mod svtav1;
pub mod vpx;
pub mod webp;
pub mod x264;
pub mod x265;

pub use picture::Picture;

/// The largest picture the HEVC and AV1 decoders take, as their highest levels do: a broken
/// file can claim any size.
#[cfg(not(feature = "fuzzing"))]
const MAX_PIXELS: u32 = 16384 * 8704;
#[cfg(feature = "fuzzing")]
const MAX_PIXELS: u32 = 1024 * 1024;
