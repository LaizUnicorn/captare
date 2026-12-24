//! Linux: GStreamer.

#[cfg(feature = "worker")]
pub mod camera;
#[cfg(feature = "worker")]
pub mod capture;
pub mod decode;
pub mod gst;
#[cfg(feature = "worker")]
pub mod sounds;
pub mod speaker;
