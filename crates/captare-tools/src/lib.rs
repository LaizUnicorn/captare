//! Captare tools: OCR, QR codes, hashing, colors, video conversion, directory indexing,
//! custom actions, folder watching, sounds and monitor test patterns.
//!
//! External programs are always started with an explicit argv (never a shell), with
//! timeouts and capped output; see [`proc`].

pub mod actions;
pub mod archive;
pub mod color;
pub mod effects_sharex;
pub mod hash;
pub mod indexer;
pub mod monitor_test;
pub mod ocr;
pub mod ocr_windows;
pub mod ping;
pub mod playback;
pub mod proc;
pub mod qr;
pub mod sound;
pub mod textfile;
pub mod video;
pub mod watch;
