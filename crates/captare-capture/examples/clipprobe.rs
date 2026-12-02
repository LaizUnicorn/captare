//! Clipboard test helper for the nested-desktop test plan (docs/desktop-testing.md):
//! prints what the clipboard of the session in `WAYLAND_DISPLAY` / `DISPLAY` holds,
//! through the same code Captare uses (data-control, or X11 / Xwayland on GNOME).
//!
//! Usage: clipprobe
fn main() -> anyhow::Result<()> {
    use captare_capture::clipboard::{ClipboardContent, get};
    match get()? {
        ClipboardContent::Empty => println!("empty"),
        ClipboardContent::Text(t) => println!("text ({} bytes): {}", t.len(), t.chars().take(200).collect::<String>()),
        ClipboardContent::Image { data, mime } => {
            let size = image::load_from_memory(&data).map(|i| format!("{}x{}", i.width(), i.height())).unwrap_or_else(|e| format!("undecodable: {e}"));
            println!("image {mime} ({} bytes, {size})", data.len());
        }
        ClipboardContent::Files(f) => println!("files: {f:?}"),
    }
    Ok(())
}
