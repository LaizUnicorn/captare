//! Procedurally drawn application/tray icon (so the binary works before the icon theme
//! files are installed). The same design ships as `assets/icons/captare.svg`, with
//! per-size drawings for 16-48 px (`assets/icons/captare-N.svg`).

use image::{Rgba, RgbaImage};

/// Draw the Captare mark: an accent rounded square with a white viewfinder and aperture dot.
/// On Windows it is the edge-to-edge variant of `packaging/windows/icon.svg` (the one in
/// captare.ico), so the tray icon is as large as the other tray and taskbar icons.
pub fn draw(size: u32, recording: bool) -> RgbaImage {
    let mut img = RgbaImage::new(size, size);
    let s = size as f32;
    let (c1, c2) = if recording { ([0xef, 0x44, 0x44], [0xb9, 0x1c, 0x1c]) } else { ([0x3d, 0xae, 0xe9], [0x63, 0x66, 0xf1]) };
    // 64-unit grid: (corner radius, inset, outer edge of the corner arms, arm length,
    // stroke, dot radius).
    let (r64, inset64, edge64, len64, w64, dot64) = if cfg!(windows) {
        // packaging/windows/icon.svg, with the bolder strokes scripts/make-ico.sh uses
        // for small sizes; arms centred on 13 with square caps.
        let (w, dot) = if size <= 24 { (7.5, 8.5) } else if size <= 40 { (6.5, 8.0) } else { (6.0, 7.5) };
        (12.0, 0.0, 13.0 - w / 2.0, 13.0 + w, w, dot)
    } else {
        linux_geometry(size)
    };
    let r = s * r64 / 64.0;
    let inset = s * inset64 / 64.0;
    for y in 0..size {
        for x in 0..size {
            let fx = x as f32 + 0.5;
            let fy = y as f32 + 0.5;
            // Rounded-rect coverage (signed distance, 1px AA).
            let qx = (fx - s / 2.0).abs() - (s / 2.0 - inset - r);
            let qy = (fy - s / 2.0).abs() - (s / 2.0 - inset - r);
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
            // Viewfinder corners, measured from their outer edge.
            let m = s * edge64 / 64.0;
            let len = s * len64 / 64.0;
            let w = (s * w64 / 64.0).max(1.0);
            let in_corner = |cx: f32, cy: f32, dx: f32, dy: f32| {
                let hx = (fx - cx) * dx;
                let hy = (fy - cy) * dy;
                (hx >= 0.0 && hx <= len && hy >= 0.0 && hy <= w) || (hy >= 0.0 && hy <= len && hx >= 0.0 && hx <= w)
            };
            let dot_d = ((fx - s / 2.0).powi(2) + (fy - s / 2.0).powi(2)).sqrt() - s * dot64 / 64.0;
            let dot = (0.5 - dot_d).clamp(0.0, 1.0);
            let wmix = if cfg!(windows) {
                let white = in_corner(m, m, 1.0, 1.0) || in_corner(s - m, m, -1.0, 1.0) || in_corner(m, s - m, 1.0, -1.0) || in_corner(s - m, s - m, -1.0, -1.0);
                if white { 1.0 } else { dot }
            } else {
                // Area coverage, so the corners have smooth edges at every size (the
                // window icon is drawn at 256 px and scaled).
                corners_coverage(x as f32, y as f32, s, m, len, w).max(dot)
            };
            for c in &mut col {
                *c = *c * (1.0 - wmix) + 255.0 * wmix;
            }
            img.put_pixel(x, y, Rgba([col[0] as u8, col[1] as u8, col[2] as u8, (cov * 255.0) as u8]));
        }
    }
    img
}

/// The Linux icon's geometry on the 64-unit grid for an icon of `size` pixels: (corner
/// radius, inset, outer edge of the corner arms, arm length, stroke, dot radius). Up to 48
/// px it is the per-size drawing installed for that size (`assets/icons/captare-N.svg`:
/// whole-pixel edges, bolder lines), above it `assets/icons/captare.svg`.
fn linux_geometry(size: u32) -> (f32, f32, f32, f32, f32, f32) {
    // (design size, inset, corner radius, arm edge, arm length, stroke, dot radius) in
    // pixels of the design size; keep in step with the SVGs.
    let (d, inset, r, edge, len, w, dot) = match size {
        0..=19 => (16.0, 0.0, 3.0, 3.0, 4.0, 2.0, 2.0),
        20..=23 => (22.0, 1.0, 4.0, 5.0, 5.0, 2.0, 2.5),
        24..=27 => (24.0, 1.0, 4.5, 5.0, 6.0, 2.0, 2.75),
        28..=39 => (32.0, 1.0, 6.0, 7.0, 8.0, 3.0, 3.5),
        40..=55 => (48.0, 2.0, 10.0, 11.0, 12.0, 4.0, 5.25),
        _ => return (14.0, 2.5, 15.2, 15.2, 4.8, 7.0),
    };
    let k = 64.0 / d;
    (r * k, inset * k, edge * k, len * k, w * k, dot * k)
}

/// How much of pixel (`x`, `y`) the four viewfinder corners cover: L shapes of arms `len`
/// long and `w` thick whose outer edges sit `m` in from each side of an `s`-pixel square.
fn corners_coverage(x: f32, y: f32, s: f32, m: f32, len: f32, w: f32) -> f32 {
    // Overlap of [a, a + 1] with [lo, hi].
    let span = |a: f32, lo: f32, hi: f32| ((a + 1.0).min(hi) - a.max(lo)).max(0.0);
    let mut cov = 0.0;
    for (cx, dx) in [(m, 1.0), (s - m, -1.0)] {
        for (cy, dy) in [(m, 1.0), (s - m, -1.0)] {
            // The pixel in the corner's own frame (arms along +x and +y from 0).
            let hx = if dx > 0.0 { x - cx } else { cx - x - 1.0 };
            let hy = if dy > 0.0 { y - cy } else { cy - y - 1.0 };
            let (along_x, along_y) = (span(hx, 0.0, len) * span(hy, 0.0, w), span(hx, 0.0, w) * span(hy, 0.0, len));
            cov += along_x + along_y - span(hx, 0.0, w) * span(hy, 0.0, w);
        }
    }
    f32::min(cov, 1.0)
}

/// Whether the tray icon shows the "update available" badge.
static BADGE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn set_badge(on: bool) {
    BADGE.store(on, std::sync::atomic::Ordering::Relaxed);
}

pub fn badge_on() -> bool {
    BADGE.load(std::sync::atomic::Ordering::Relaxed)
}

/// The tray icon image: the colored mark, the monochrome glyph, or the recording icon,
/// with the update badge when it is on.
pub fn tray_image(size: u32, recording: bool, mono: Option<[u8; 3]>) -> RgbaImage {
    let mut img = match mono {
        Some(c) if !recording => draw_mono(size, c),
        _ => draw(size, recording),
    };
    if badge_on() {
        draw_badge(&mut img);
    }
    img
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

/// The monochrome tray glyph: viewfinder corners and aperture dot in `color` on a
/// transparent background (matches `assets/icons/captare-symbolic.svg`).
pub fn draw_mono(size: u32, color: [u8; 3]) -> RgbaImage {
    let mut img = RgbaImage::new(size, size);
    let s = size as f32;
    // The colored icon's mark (assets/icons/captare.svg: a 33.6-unit viewfinder with
    // 15.2-unit arms, 4.8-unit strokes and a 7-unit dot), scaled to fill 76% of the icon,
    // so both styles have the same proportions.
    let u = s * 0.76 / 33.6;
    let (m, len, w) = (s * 0.12, 15.2 * u, (4.8 * u).max(1.5));
    for y in 0..size {
        for x in 0..size {
            let (fx, fy) = (x as f32 + 0.5, y as f32 + 0.5);
            let in_corner = |cx: f32, cy: f32, dx: f32, dy: f32| {
                let hx = (fx - cx) * dx;
                let hy = (fy - cy) * dy;
                (hx >= 0.0 && hx <= len && hy >= 0.0 && hy <= w) || (hy >= 0.0 && hy <= len && hx >= 0.0 && hx <= w)
            };
            let corner = in_corner(m, m, 1.0, 1.0) || in_corner(s - m, m, -1.0, 1.0) || in_corner(m, s - m, 1.0, -1.0) || in_corner(s - m, s - m, -1.0, -1.0);
            let dot_d = ((fx - s / 2.0).powi(2) + (fy - s / 2.0).powi(2)).sqrt() - 7.0 * u;
            let a = if corner { 1.0 } else { (0.5 - dot_d).clamp(0.0, 1.0) };
            if a > 0.0 {
                img.put_pixel(x, y, Rgba([color[0], color[1], color[2], (a * 255.0) as u8]));
            }
        }
    }
    img
}

#[cfg(test)]
mod tests {
    /// At the sizes the per-size SVGs are drawn for, the corners sit on whole pixels (no
    /// half-covered, blurred edge) and the arms of neighbouring corners don't touch.
    #[cfg(not(windows))]
    #[test]
    fn linux_small_icons_are_on_whole_pixels() {
        for size in [16u32, 22, 24, 32, 48] {
            let (_, _, edge64, len64, w64, _) = super::linux_geometry(size);
            let s = size as f32;
            let (m, len, w) = (s * edge64 / 64.0, s * len64 / 64.0, s * w64 / 64.0);
            for y in 0..size {
                for x in 0..size {
                    let c = super::corners_coverage(x as f32, y as f32, s, m, len, w);
                    assert!(c < 1e-3 || c > 1.0 - 1e-3, "{size} px: pixel {x},{y} is {c} covered");
                }
            }
            // The gap between the top two arms: empty.
            let top = (m + w / 2.0) as u32;
            assert!(super::corners_coverage((size / 2) as f32, top as f32, s, m, len, w) < 1e-3, "{size} px: the arms touch");
            assert!(super::corners_coverage((size / 2 - 1) as f32, top as f32, s, m, len, w) < 1e-3, "{size} px: the arms touch");
            // The colored icon there: white arms on the accent color.
            let img = super::draw(size, false);
            let p = img.get_pixel(m as u32, top);
            assert!(p[0] > 250 && p[1] > 250 && p[2] > 250 && p[3] == 255, "{size} px: {p:?}");
            if let Some(dir) = std::env::var_os("CAPTARE_ICON_PNG_DIR") {
                img.save(std::path::Path::new(&dir).join(format!("linux-{size}.png"))).unwrap();
            }
        }
        if let Some(dir) = std::env::var_os("CAPTARE_ICON_PNG_DIR") {
            super::draw(256, false).save(std::path::Path::new(&dir).join("linux-256.png")).unwrap();
            for size in [22u32, 33, 44] {
                super::draw_mono(size, [35, 38, 41]).save(std::path::Path::new(&dir).join(format!("mono-{size}.png"))).unwrap();
            }
        }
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
}

