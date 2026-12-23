//! Procedurally drawn application/tray icon (so the binary works before the icon theme
//! files are installed). One design on every system, `assets/icons/captare.svg`: captare.ico
//! is made from the same drawing, and Linux has its 16-48 px versions, with their bolder lines,
//! as files (`assets/icons/captare-N.svg`).

use image::{Rgba, RgbaImage};

/// The mark on its 64-unit grid for an icon of `size` pixels: (outer edge of the corner
/// arms, arm length, stroke, dot radius). The arms are centred on 13 with square caps;
/// small sizes have the bolder lines scripts/make-ico.sh uses for them.
fn geometry(size: u32) -> (f32, f32, f32, f32) {
    let (w, dot) = match size {
        0..=24 => (7.5, 8.5),
        25..=40 => (6.5, 8.0),
        _ => (6.0, 7.5),
    };
    (13.0 - w / 2.0, 13.0 + w, w, dot)
}

/// How much of the pixel at (`x`, `y`) the mark covers (0-1) in an icon of `size` pixels: the
/// viewfinder's corners and the aperture dot, for both icon styles.
fn mark(size: u32, x: u32, y: u32) -> f32 {
    let s = size as f32;
    let (fx, fy) = (x as f32 + 0.5, y as f32 + 0.5);
    let (edge, len, w, dot) = geometry(size);
    // Every corner folded onto the top-left one, measured from its outer edge.
    let (hx, hy) = (fx.min(s - fx) - s * edge / 64.0, fy.min(s - fy) - s * edge / 64.0);
    let (len, w) = (s * len / 64.0, (s * w / 64.0).max(1.0));
    // Whole pixels, so the thin lines stay sharp.
    if (hx >= 0.0 && hx <= len && hy >= 0.0 && hy <= w) || (hy >= 0.0 && hy <= len && hx >= 0.0 && hx <= w) {
        return 1.0;
    }
    (0.5 - (((fx - s / 2.0).powi(2) + (fy - s / 2.0).powi(2)).sqrt() - s * dot / 64.0)).clamp(0.0, 1.0)
}

/// Draw the Captare mark: an accent rounded square, edge to edge so it is as large as the
/// other tray and taskbar icons, with a white viewfinder and aperture dot.
pub fn draw(size: u32, recording: bool) -> RgbaImage {
    let mut img = RgbaImage::new(size, size);
    let s = size as f32;
    let (c1, c2) = if recording { ([0xef, 0x44, 0x44], [0xb9, 0x1c, 0x1c]) } else { ([0x3d, 0xae, 0xe9], [0x63, 0x66, 0xf1]) };
    let r = s * 12.0 / 64.0;
    for y in 0..size {
        for x in 0..size {
            let fx = x as f32 + 0.5;
            let fy = y as f32 + 0.5;
            // Rounded-rect coverage (signed distance, 1px AA).
            let qx = (fx - s / 2.0).abs() - (s / 2.0 - r);
            let qy = (fy - s / 2.0).abs() - (s / 2.0 - r);
            let d = (qx.max(0.0).powi(2) + qy.max(0.0).powi(2)).sqrt() + qx.max(qy).min(0.0) - r;
            let cov = (0.5 - d).clamp(0.0, 1.0);
            if cov <= 0.0 {
                continue;
            }
            let t = (fx + fy) / (2.0 * s);
            let mut col = [0f32; 3];
            for i in 0..3 {
                col[i] = c1[i] as f32 * (1.0 - t) + c2[i] as f32 * t;
            }
            let wmix = mark(size, x, y);
            for c in &mut col {
                *c = *c * (1.0 - wmix) + 255.0 * wmix;
            }
            img.put_pixel(x, y, Rgba([col[0] as u8, col[1] as u8, col[2] as u8, (cov * 255.0) as u8]));
        }
    }
    img
}

/// Whether the tray icon shows the "update available" badge.
static BADGE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn set_badge(on: bool) {
    BADGE.store(on, std::sync::atomic::Ordering::Relaxed);
}

pub fn badge_on() -> bool {
    BADGE.load(std::sync::atomic::Ordering::Relaxed)
}

/// The monochrome icon's color while recording, the red of the colored one: readable on
/// light and dark panels.
const MONO_RECORDING: [u8; 3] = [0xef, 0x44, 0x44];

/// The tray icon image, in the style set in the settings (`mono` is the monochrome one's
/// color): red while recording, and with the update badge when it is on.
pub fn tray_image(size: u32, recording: bool, mono: Option<[u8; 3]>) -> RgbaImage {
    let mut img = match mono {
        Some(c) => draw_mono(size, if recording { MONO_RECORDING } else { c }),
        None => draw(size, recording),
    };
    if badge_on() {
        draw_badge(&mut img);
    }
    let progress = PROGRESS.load(std::sync::atomic::Ordering::Relaxed);
    if progress != NO_PROGRESS {
        draw_progress(&mut img, progress);
    }
    img
}

/// Percent of the upload the tray icon shows; [`NO_PROGRESS`]: none.
static PROGRESS: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(NO_PROGRESS);
const NO_PROGRESS: u8 = u8::MAX;

pub fn set_progress(percent: Option<u8>) {
    PROGRESS.store(percent.map_or(NO_PROGRESS, |p| p.min(100)), std::sync::atomic::Ordering::Relaxed);
}

/// A bar along the bottom edge, filled to `percent`: green on a dark track, to be seen on
/// light and dark panels.
fn draw_progress(img: &mut RgbaImage, percent: u8) {
    let (w, h) = img.dimensions();
    let thick = (h / 5).max(3);
    let filled = (w * u32::from(percent) + 50) / 100;
    for y in h.saturating_sub(thick)..h {
        for x in 0..w {
            let edge = y == h - thick || y + 1 == h || x == 0 || x + 1 == w;
            img.put_pixel(x, y, if x < filled && !edge { Rgba([0x4a, 0xde, 0x80, 255]) } else { Rgba([0x1f, 0x29, 0x37, 255]) });
        }
    }
}

/// A red disc with a white "!" in the top-right corner ("an update is available").
pub fn draw_badge(img: &mut RgbaImage) {
    let s = img.width().min(img.height()) as f32;
    let r = (s * 0.27).max(3.5);
    let (cx, cy) = (s - r, r);
    // Exclamation mark: a bar and a dot, centred in the disc.
    let bw = (r * 0.36).max(1.0);
    let (bar_top, bar_bottom) = (cy - r * 0.62, cy + r * 0.12);
    let dot_c = cy + r * 0.5;
    let dot_r = bw * 0.62;
    for y in 0..img.height() {
        for x in 0..img.width() {
            let (fx, fy) = (x as f32 + 0.5, y as f32 + 0.5);
            let d = ((fx - cx).powi(2) + (fy - cy).powi(2)).sqrt();
            let disc = (r + 0.5 - d).clamp(0.0, 1.0);
            if disc <= 0.0 {
                continue;
            }
            let in_bar = (fx - cx).abs() <= bw / 2.0 && fy >= bar_top && fy <= bar_bottom;
            let dd = ((fx - cx).powi(2) + (fy - dot_c).powi(2)).sqrt();
            let white = if in_bar { 1.0 } else { (dot_r + 0.5 - dd).clamp(0.0, 1.0) };
            let red = [0xe5_u8, 0x39, 0x35];
            let col: Vec<f32> = red.iter().map(|c| *c as f32 * (1.0 - white) + 255.0 * white).collect();
            let p = img.get_pixel_mut(x, y);
            // Over whatever is below (the icon, or transparency).
            let a = disc;
            let below_a = p[3] as f32 / 255.0;
            let out_a = a + below_a * (1.0 - a);
            for i in 0..3 {
                p[i] = ((col[i] * a + p[i] as f32 * below_a * (1.0 - a)) / out_a.max(1e-6)).round() as u8;
            }
            p[3] = (out_a * 255.0).round() as u8;
        }
    }
}

/// Tray pixmap sizes: the panel sizes (16, 22, 24 px) at the usual display scales (100,
/// 125, 150, 175, 200 %), so the host finds one at its exact size instead of scaling the
/// next larger one down (which blurs the thin lines).
#[cfg(target_os = "linux")]
pub const TRAY_PIXMAP_SIZES: [u32; 14] = [16, 20, 22, 24, 28, 30, 32, 33, 36, 39, 42, 44, 48, 64];

/// Tray icon pixmaps at the common panel sizes (the host picks the closest), so the
/// monochrome icon stays crisp without being scaled.
#[cfg(target_os = "linux")]
pub fn tray_pixmaps(recording: bool, mono: Option<[u8; 3]>) -> Vec<ksni::Icon> {
    TRAY_PIXMAP_SIZES.into_iter().map(|s| tray_pixmap_sized(s, recording, mono)).collect()
}

#[cfg(target_os = "linux")]
fn tray_pixmap_sized(size: u32, recording: bool, mono: Option<[u8; 3]>) -> ksni::Icon {
    let img = tray_image(size, recording, mono);
    // SNI wants ARGB32 in network byte order.
    let mut data = Vec::with_capacity(img.as_raw().len());
    for p in img.pixels() {
        data.extend_from_slice(&[p[3], p[0], p[1], p[2]]);
    }
    ksni::Icon { width: size as i32, height: size as i32, data }
}

/// The tray icon's pixels; `recording` shows the recording mark.
#[cfg(any(windows, target_os = "macos"))]
pub fn tray_rgba(recording: bool, mono: Option<[u8; 3]>) -> (Vec<u8>, u32, u32) {
    let size = tray_size();
    let img = tray_image(size, recording, mono);
    (img.into_raw(), size, size)
}

/// Pixel size the tray shows the icon at. Windows: the small-icon size at the display
/// scaling (20 px at 125 %), drawn at exactly that size rather than scaled down from 64 px,
/// which blurred the thin lines.
#[cfg(any(windows, target_os = "macos"))]
fn tray_size() -> u32 {
    #[cfg(windows)]
    {
        use windows::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_CXSMICON};
        let s = unsafe { GetSystemMetrics(SM_CXSMICON) };
        if (12..=256).contains(&s) {
            return s as u32;
        }
    }
    64
}

/// Window icon handed to the compositor (`xdg-toplevel-icon` on Wayland, `_NET_WM_ICON` on
/// X11) so taskbars show it even before the desktop entry is indexed.
pub fn window_icon() -> Option<std::sync::Arc<RgbaImage>> {
    static ICON: std::sync::OnceLock<std::sync::Arc<RgbaImage>> = std::sync::OnceLock::new();
    Some(ICON.get_or_init(|| std::sync::Arc::new(draw(256, false))).clone())
}

/// The monochrome tray icon: the colored icon's mark alone, in `color` on a transparent
/// background (`assets/icons/captare-symbolic.svg` is the same).
pub fn draw_mono(size: u32, color: [u8; 3]) -> RgbaImage {
    let [r, g, b] = color;
    RgbaImage::from_fn(size, size, |x, y| match mark(size, x, y) {
        a if a > 0.0 => Rgba([r, g, b, (a * 255.0) as u8]),
        _ => Rgba([0; 4]),
    })
}

#[cfg(test)]
mod tests {
    /// The icons installed on Linux are the Windows icon (packaging/windows/icon.svg with the
    /// line widths captare.ico has at that size), and Captare draws the same mark: the arms of
    /// neighbouring corners never touch.
    #[test]
    fn linux_icons_are_the_windows_icon() {
        let root = concat!(env!("CARGO_MANIFEST_DIR"), "/../../");
        let drawing = |svg: &str| svg.lines().filter(|l| ["<path", "<rect", "<circle", "<stop", "stroke-width"].iter().any(|t| l.contains(t))).map(String::from).collect::<Vec<_>>();
        let windows = std::fs::read_to_string(format!("{root}packaging/windows/icon.svg")).unwrap();
        for size in [16u32, 22, 24, 32, 48] {
            let (_, _, stroke, radius) = super::geometry(size);
            let svg = std::fs::read_to_string(format!("{root}assets/icons/captare-{size}.svg")).unwrap();
            assert_eq!(drawing(&svg), drawing(&windows.replace("STROKE", &stroke.to_string()).replace("RADIUS", &radius.to_string())), "{size} px");
            assert!(svg.contains(&format!("width=\"{size}\" height=\"{size}\" viewBox=\"0 0 64 64\"")), "{size} px");
            let img = super::draw(size, false);
            let white = |x: u32, y: u32| img.get_pixel(x, y).0 == [255, 255, 255, 255];
            let a = (0..size).find(|&x| white(x, x)).unwrap();
            let e = (a..size).find(|&x| !white(x, a)).unwrap();
            assert!(e < size - e, "{size} px: the arms touch");
            if let Some(dir) = std::env::var_os("CAPTARE_ICON_PNG_DIR") {
                img.save(std::path::Path::new(&dir).join(format!("icon-{size}.png"))).unwrap();
            }
        }
        if let Some(dir) = std::env::var_os("CAPTARE_ICON_PNG_DIR") {
            super::draw(256, false).save(std::path::Path::new(&dir).join("icon-256.png")).unwrap();
            for size in [22u32, 33, 44] {
                super::draw_mono(size, [35, 38, 41]).save(std::path::Path::new(&dir).join(format!("mono-{size}.png"))).unwrap();
            }
        }
        // The large drawing: the app icon, the README's logo and captare.ico's source.
        let lines = |p: &str| std::fs::read_to_string(format!("{root}{p}")).unwrap().lines().filter(|l| l.contains("<path") || l.contains("<rect") || l.contains("<circle") || l.contains("stroke-width")).map(|l| l.replace("STROKE", "6").replace("RADIUS", "7.5")).collect::<Vec<_>>();
        let logo = lines("assets/icons/captare-logo.svg");
        assert_eq!(lines("assets/icons/captare.svg"), logo);
        assert_eq!(lines("packaging/windows/icon.svg"), logo);
    }

    /// The monochrome icon is the white mark of the colored one, pixel for pixel, and turns
    /// red while recording instead of changing into the colored icon.
    #[test]
    fn the_monochrome_icon_is_the_colored_icons_mark() {
        for size in [16u32, 20, 22, 24, 28, 32, 44, 64] {
            let (color, mono) = (super::draw(size, false), super::draw_mono(size, [1, 2, 3]));
            for (x, y, p) in mono.enumerate_pixels() {
                let white = color.get_pixel(x, y).0 == [255; 4];
                assert_eq!(p[3] == 255, white, "{size} px at {x},{y}");
            }
            let recording = super::draw_mono(size, super::MONO_RECORDING);
            assert_eq!(super::tray_image(size, true, Some([1, 2, 3])), recording);
            assert_ne!(super::tray_image(size, true, None), recording);
            assert!(recording.pixels().zip(mono.pixels()).all(|(a, b)| a[3] == b[3]), "{size} px: another shape");
        }
        // The file desktops tint themselves: the mark at its smallest size, filled.
        let (edge, len, w, dot) = super::geometry(22);
        let (a, b, c) = (edge + w, edge + len, 64.0 - edge);
        let svg = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../assets/icons/captare-symbolic.svg")).unwrap();
        assert!(svg.contains(&format!("M{edge} {edge}H{b}V{a}H{a}V{b}H{edge}Z")), "{svg}");
        assert!(svg.contains(&format!("M{c} {c}H{}V{}H{}V{}H{c}Z", 64.0 - b, 64.0 - a, 64.0 - a, 64.0 - b)), "{svg}");
        assert!(svg.contains(&format!("r=\"{dot}\"")), "{svg}");
    }

    #[test]
    fn badge_is_red_with_a_white_mark_in_the_top_right() {
        for size in [16, 22, 32, 64] {
            let mut img = super::draw(size, false);
            super::draw_badge(&mut img);
            let s = size as f32;
            let r = (s * 0.27).max(3.5);
            // On the disc, beside the mark: red.
            let p = img.get_pixel((s - r * 0.35) as u32, (r * 1.3) as u32);
            assert!(p[0] > 180 && p[1] < 120 && p[2] < 120, "{size}: {p:?}");
            // The bar of the "!": white.
            let p = img.get_pixel((s - r) as u32, (r * 0.75) as u32);
            assert!(p[0] > 200 && p[1] > 200 && p[2] > 200, "{size}: {p:?}");
            // The bottom-left corner is untouched.
            assert_eq!(img.get_pixel(size / 4, size * 3 / 4), super::draw(size, false).get_pixel(size / 4, size * 3 / 4));
            if let Some(dir) = std::env::var_os("CAPTARE_BADGE_PNG_DIR") {
                img.save(std::path::Path::new(&dir).join(format!("badge-{size}.png"))).unwrap();
            }
        }
    }

    #[test]
    fn progress_is_a_bar_at_the_bottom() {
        for size in [16, 20, 32] {
            let plain = super::draw(size, false);
            let mut img = plain.clone();
            super::draw_progress(&mut img, 50);
            let green = |x: u32| img.get_pixel(x, size - 2).0 == [0x4a, 0xde, 0x80, 255];
            assert!(green(2) && green(size / 2 - 1) && !green(size / 2) && !green(size - 2));
            assert_eq!(img.get_pixel(size / 2, size / 2), plain.get_pixel(size / 2, size / 2), "the icon stays above it");
        }
    }
}
