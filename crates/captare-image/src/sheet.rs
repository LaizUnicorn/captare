//! A plain picture made of boxes and text (the History statistics to share).

use tiny_skia::{FillRule, Paint, Pixmap, Transform};

use crate::{Rgba, RgbaImage, skia_color};

pub struct Sheet(Pixmap);

impl Sheet {
    /// `None` for a size that can't be a picture.
    pub fn new(width: u32, height: u32, background: Rgba) -> Option<Sheet> {
        let mut p = Pixmap::new(width, height)?;
        p.fill(skia_color(background));
        Some(Sheet(p))
    }

    /// A filled box with corners of `radius`.
    pub fn fill(&mut self, x: f32, y: f32, w: f32, h: f32, radius: f32, color: Rgba) {
        if let Some(path) = crate::effects::rounded_rect(x, y, w, h, radius) {
            let mut paint = Paint::default();
            paint.set_color(skia_color(color));
            paint.anti_alias = true;
            self.0.fill_path(&path, &paint, FillRule::Winding, Transform::identity(), None);
        }
    }

    /// Text with its top-left corner at `x`, `y`.
    pub fn text(&mut self, text: &str, x: f32, y: f32, size: f32, color: Rgba, bold: bool) {
        crate::text::draw_text(&mut self.0, text, x, y, size, color, "sans-serif", bold, false);
    }

    pub fn finish(self) -> RgbaImage {
        crate::from_pixmap(&self.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn boxes_land_where_they_should() {
        let mut s = Sheet::new(20, 10, Rgba::BLACK).unwrap();
        s.fill(4.0, 2.0, 6.0, 5.0, 0.0, Rgba::WHITE);
        s.fill(0.0, 0.0, 0.0, 5.0, 1.0, Rgba::RED);
        let img = s.finish();
        assert_eq!((img.dimensions(), img.get_pixel(5, 3).0, img.get_pixel(12, 3).0), ((20, 10), [255; 4], [0, 0, 0, 255]));
        assert!(Sheet::new(0, 5, Rgba::BLACK).is_none());
    }
}
