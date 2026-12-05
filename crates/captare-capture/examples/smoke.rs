//! Live smoke test: prints what Captare detects on this desktop (session, compositor,
//! Wayland globals, backend chain, window source, overlay surface), then the backend,
//! layout, window list and cursor, and saves a full stitch.
//!
//! Usage: cargo run -p captare-capture --example smoke -- <output.png> [auto|kwin|gnome|portal|x11|wlr|ext] [--no-capture]
use captare_core::config::CaptureBackend;

fn main() -> anyhow::Result<()> {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let no_capture = args.iter().any(|a| a == "--no-capture");
    args.retain(|a| a != "--no-capture");
    let mut args = args.into_iter();
    let out = args.next().unwrap_or_else(|| "smoke.png".into());
    let backend = match args.next().as_deref() {
        Some("kwin") => CaptureBackend::Kwin,
        Some("gnome") => CaptureBackend::Gnome,
        Some("portal") => CaptureBackend::Portal,
        Some("x11") => CaptureBackend::X11,
        Some("wlr") => CaptureBackend::WlrScreencopy,
        Some("ext") => CaptureBackend::ExtImageCopy,
        _ => CaptureBackend::Auto,
    };
    for (k, v) in captare_capture::diagnostics() {
        println!("{k}: {v}");
    }
    println!("transparent overlay: {}", captare_capture::supports_transparent_overlay());
    let c = captare_capture::Capturer::new(backend)?;
    println!("backend={}", c.backend_name());
    let layout = c.layout()?;
    for m in &layout.monitors {
        println!("monitor {} logical={:?} phys={}x{} scale={} primary={}", m.name, m.logical, m.physical_width, m.physical_height, m.scale, m.primary);
    }
    let t = std::time::Instant::now();
    match c.windows() {
        Ok(w) => {
            println!("{} windows with positions ({:?})", w.len(), t.elapsed());
            for w in w.iter().take(8) {
                println!("  {:?} {:?} active={} {:?}", w.app_id, w.title.chars().take(40).collect::<String>(), w.active, w.logical);
            }
        }
        Err(e) => println!("windows error: {e:#}"),
    }
    // What the region overlay snaps to: windows plus the client areas listed before them.
    if let Ok(t) = c.snap_targets() {
        println!("{} snap targets, {} of them client areas", t.len(), t.iter().filter(|w| w.part).count());
        for w in t.iter().take(12) {
            println!("  {} {:?} {:?}", if w.part { "client" } else { "window" }, w.app_id, w.logical);
        }
    }
    match c.active_window() {
        Ok(w) => println!("active window: {:?}", w.map(|w| (w.app_id, w.logical))),
        Err(e) => println!("active window error: {e:#}"),
    }
    println!("cursor={:?}", c.cursor_position());
    if no_capture {
        return Ok(());
    }
    let t = std::time::Instant::now();
    let shots = c.capture_monitors(false)?;
    println!("captured {} monitors in {:?}", shots.len(), t.elapsed());
    for s in &shots {
        println!("  {} -> {}x{}", s.monitor.name, s.image.width(), s.image.height());
    }
    let img = captare_capture::stitch_all(&shots);
    img.save(&out)?;
    println!("saved {} ({}x{})", out, img.width(), img.height());
    Ok(())
}
