//! Captare's media helper (`captare-media`), which replaced FFmpeg.

/// Earlier versions downloaded FFmpeg into a folder of their own in Captare's data folder
/// when the package had none. Nothing uses it any more: it is removed, off the UI thread.
pub fn remove_old_ffmpeg() {
    let dir = captare_core::paths::data_dir().join("ffmpeg");
    if !dir.is_dir() {
        return;
    }
    let _ = std::thread::Builder::new().name("captare-old-ffmpeg".into()).spawn(move || match std::fs::remove_dir_all(&dir) {
        Ok(()) => log::info!("removed the FFmpeg earlier versions downloaded ({})", dir.display()),
        Err(e) => log::debug!("the FFmpeg earlier versions downloaded stays in {}: {e}", dir.display()),
    });
}
