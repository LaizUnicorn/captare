#![cfg(any(target_os = "linux", target_os = "freebsd"))]
mod linux;

pub use linux::{current_platform, linux_platform};

static DROPPED_TEXT: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

pub(crate) fn set_dropped_text(text: Option<String>) {
    *DROPPED_TEXT.lock().unwrap_or_else(|e| e.into_inner()) = text;
}

/// Captare: the text of a drop that has no files (its `ExternalPaths` are empty), once.
pub fn take_dropped_text() -> Option<String> {
    DROPPED_TEXT.lock().unwrap_or_else(|e| e.into_inner()).take()
}
