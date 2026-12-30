//! A window with its real transparency: rounded corners, see-through parts and the shadow.
//! The screen only shows them mixed with what is behind, so the window is grabbed over white
//! and over black (as ShareX does); the difference tells how see-through each pixel is.

use super::*;
use super::layered::Layered;
use windows::Win32::Graphics::Dwm::DwmFlush;

/// How far a shadow reaches, in unscaled pixels.
const SHADOW: i32 = 60;

/// `picture` (the window `id`, just captured) with what is behind the window taken out, and with
/// its `shadow` around it. `None` when that can't be told: the window moved, is maximized, or
/// changes all the time.
pub fn window_with_alpha(id: &str, picture: &RgbaImage, shadow: bool) -> Option<RgbaImage> {
    let hwnd = usize::from_str_radix(id.trim_start_matches("0x"), 16).ok().map(|h| HWND(h as *mut _))?;
    let info = window_info(hwnd, hwnd, &mut HashMap::new())?;
    let mons = physical_monitors();
    let desktop = mons.iter().fold(Rect::default(), |acc, m| acc.union(&m.physical));
    let window = info.logical.intersect(&desktop)?;
    if (window.w as u32, window.h as u32) != picture.dimensions() {
        log::debug!("no transparency: the window is {}×{}, its picture {}×{}", window.w, window.h, picture.width(), picture.height());
        return None;
    }
    // SAFETY: only reads the style.
    if unsafe { GetWindowLongW(hwnd, GWL_STYLE) } as u32 & WS_MAXIMIZE.0 != 0 {
        return None;
    }
    let scale = monitor_for(&mons, window).map_or(1.0, |m| m.monitor.scale);
    let m = if shadow { (SHADOW as f64 * scale) as i32 } else { 0 };
    let area = Rect::new(window.x - m, window.y - m, window.w + 2 * m, window.h + 2 * m).intersect(&desktop)?;
    let grabbed = on_both(hwnd, area);
    match grabbed {
        Ok(Some((white, black))) => {
            let mut img = from_both(&white, &black);
            keep_solid(&mut img, picture, (window.x - area.x, window.y - area.y));
            if shadow { Some(cropped(img)) } else { without_shadow(&mut img, (16.0 * scale) as u32); Some(img) }
        }
        Ok(None) => {
            log::info!("no transparency for this capture: the window kept changing");
            None
        }
        Err(e) => {
            log::warn!("no transparency for this capture: {e:#}");
            None
        }
    }
}

/// `area` with white and with black behind `hwnd`.
fn on_both(hwnd: HWND, area: Rect) -> Result<Option<(RgbaImage, RgbaImage)>> {
    let back = Layered::new(false)?;
    let mut fill = vec![255u8; area.w as usize * area.h as usize * 4];
    let shown = |pixels: &[u8]| -> Result<RgbaImage> {
        back.show(area, pixels)?;
        // SAFETY: plain calls on our own window; `hwnd` may be gone, which is an error.
        unsafe {
            SetWindowPos(back.0, Some(hwnd), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE).context("placing the background")?;
            let _ = DwmFlush();
            let _ = DwmFlush();
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
        grab(area, false)
    };
    let white = shown(&fill)?;
    fill.as_chunks_mut::<4>().0.fill([0, 0, 0, 255]);
    let black = shown(&fill)?;
    fill.fill(255);
    let again = shown(&fill)?;
    Ok((white == again).then_some((white, black)))
}

/// The picture that gives `white` over white and `black` over black.
fn from_both(white: &RgbaImage, black: &RgbaImage) -> RgbaImage {
    let mut out = black.clone();
    for (o, w) in out.pixels_mut().zip(white.pixels()) {
        let b = o.0;
        // The least difference: colors that round differently must not look see-through.
        let through = (0..3).map(|i| w.0[i].saturating_sub(b[i])).min().unwrap_or(0);
        let a = 255 - through as u32;
        *o = match a {
            255 => image::Rgba([b[0], b[1], b[2], 255]),
            0 => image::Rgba([0; 4]),
            a => image::Rgba([0, 1, 2].map(|i| (b[i] as u32 * 255 / a).min(255) as u8).into_iter().chain([a as u8]).collect::<Vec<_>>().try_into().unwrap_or([0; 4])),
        };
    }
    out
}

/// Where the window is solid, its pixels are those of `picture`, captured first (and maybe drawn
/// on); `at` is its corner in `img`.
fn keep_solid(img: &mut RgbaImage, picture: &RgbaImage, at: (i32, i32)) {
    for (x, y, p) in picture.enumerate_pixels() {
        if let Some(o) = img.get_pixel_mut_checked((x as i32 + at.0) as u32, (y as i32 + at.1) as u32)
            && o.0[3] == 255
        {
            *o = image::Rgba([p.0[0], p.0[1], p.0[2], 255]);
        }
    }
}

/// Take what is left of the shadow out of the rounded corners.
fn without_shadow(img: &mut RgbaImage, corner: u32) {
    let (w, h) = img.dimensions();
    let c = corner.min(w / 2).min(h / 2);
    for y in (0..c).chain(h - c..h) {
        for x in (0..c).chain(w - c..w) {
            let p = &mut img.get_pixel_mut(x, y).0;
            if p[3] < 255 {
                // The shadow is never this dense; the corner's soft edge is.
                p[3] = ((p[3] as i32 - 110).max(0) * 255 / 145) as u8;
            }
        }
    }
}

/// Without the empty edges.
fn cropped(img: RgbaImage) -> RgbaImage {
    let (mut x0, mut y0, mut x1, mut y1) = (u32::MAX, u32::MAX, 0, 0);
    for (x, y, p) in img.enumerate_pixels() {
        if p.0[3] > 0 {
            (x0, y0, x1, y1) = (x0.min(x), y0.min(y), x1.max(x + 1), y1.max(y + 1));
        }
    }
    if x0 >= x1 || (x0, y0, x1, y1) == (0, 0, img.width(), img.height()) {
        return img;
    }
    image::imageops::crop_imm(&img, x0, y0, x1 - x0, y1 - y0).to_image()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_behind_is_taken_out() {
        // Solid red, half a black shadow, nothing, a half see-through blue.
        let white = RgbaImage::from_raw(4, 1, vec![200, 0, 0, 255, 127, 127, 127, 255, 255, 255, 255, 255, 127, 127, 255, 255]).unwrap();
        let black = RgbaImage::from_raw(4, 1, vec![200, 0, 0, 255, 0, 0, 0, 255, 0, 0, 0, 255, 0, 0, 128, 255]).unwrap();
        let img = from_both(&white, &black);
        assert_eq!(img.get_pixel(0, 0).0, [200, 0, 0, 255]);
        assert_eq!(img.get_pixel(1, 0).0, [0, 0, 0, 128]);
        assert_eq!(img.get_pixel(2, 0).0, [0, 0, 0, 0]);
        assert_eq!(img.get_pixel(3, 0).0, [0, 0, 255, 128]);
        assert_eq!(cropped(RgbaImage::from_fn(9, 9, |x, y| image::Rgba([1, 1, 1, if x == 4 && y > 5 { 9 } else { 0 }]))).dimensions(), (1, 3));
    }

    #[test]
    fn solid_parts_come_from_the_first_picture() {
        let mut img = RgbaImage::from_pixel(4, 4, image::Rgba([1, 1, 1, 255]));
        img.put_pixel(1, 1, image::Rgba([0, 0, 0, 40]));
        keep_solid(&mut img, &RgbaImage::from_pixel(2, 2, image::Rgba([9, 9, 9, 255])), (1, 1));
        assert_eq!(img.get_pixel(0, 0).0, [1, 1, 1, 255]);
        assert_eq!(img.get_pixel(1, 1).0, [0, 0, 0, 40]);
        assert_eq!(img.get_pixel(2, 2).0, [9, 9, 9, 255]);
    }
}
