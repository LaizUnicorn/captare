//! Multi-layer stack, blend modes, compositing, and memory-bounded layer undo/redo
//! for the Pixel Editor. Pure logic (no UI) so it can be thoroughly unit-tested.

use image::{Rgba, RgbaImage};

/// Compositing blend mode for a pixel or photo layer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::ui::tools_more) enum BlendMode {
    #[default]
    Normal,
    Multiply,
    Screen,
    Overlay,
    Darken,
    Lighten,
    Difference,
}

impl BlendMode {
    pub(in crate::ui::tools_more) const ALL: &'static [BlendMode] = &[
        BlendMode::Normal,
        BlendMode::Multiply,
        BlendMode::Screen,
        BlendMode::Overlay,
        BlendMode::Darken,
        BlendMode::Lighten,
        BlendMode::Difference,
    ];

    pub(in crate::ui::tools_more) fn label(self) -> &'static str {
        match self {
            BlendMode::Normal => "Normal",
            BlendMode::Multiply => "Multiply",
            BlendMode::Screen => "Screen",
            BlendMode::Overlay => "Overlay",
            BlendMode::Darken => "Darken",
            BlendMode::Lighten => "Lighten",
            BlendMode::Difference => "Diff",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Layer {
    pub(super) name: String,
    pub(super) image: RgbaImage,
    pub(super) visible: bool,
    /// Layer opacity in percent (0..=100).
    pub(super) opacity: u8,
    pub(super) blend: BlendMode,
}

impl Layer {
    pub(super) fn new(name: impl Into<String>, image: RgbaImage) -> Self {
        Self { name: name.into(), image, visible: true, opacity: 100, blend: BlendMode::Normal }
    }
}

/// Ordered bottom-to-top stack of equal-sized RGBA layers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct LayerStack {
    pub(super) layers: Vec<Layer>,
    pub(super) active: usize,
    next_num: usize,
}

impl LayerStack {
    pub(super) fn single(name: impl Into<String>, image: RgbaImage) -> Self {
        Self { layers: vec![Layer::new(name, image)], active: 0, next_num: 2 }
    }

    pub(super) fn dimensions(&self) -> (u32, u32) {
        self.layers.first().map(|l| l.image.dimensions()).unwrap_or((0, 0))
    }

    pub(super) fn active_layer(&self) -> &Layer {
        let i = self.active.min(self.layers.len().saturating_sub(1));
        &self.layers[i]
    }

    pub(super) fn active_image(&self) -> &RgbaImage {
        &self.active_layer().image
    }

    pub(super) fn active_image_mut(&mut self) -> &mut RgbaImage {
        let i = self.active.min(self.layers.len().saturating_sub(1));
        &mut self.layers[i].image
    }

    pub(super) fn active_layer_mut(&mut self) -> &mut Layer {
        let i = self.active.min(self.layers.len().saturating_sub(1));
        &mut self.layers[i]
    }

    pub(super) fn set_active(&mut self, idx: usize) {
        if idx < self.layers.len() {
            self.active = idx;
        }
    }

    pub(super) fn add_blank(&mut self) {
        let (w, h) = self.dimensions();
        let name = format!("Layer {}", self.next_num);
        self.next_num += 1;
        let insert_at = (self.active + 1).min(self.layers.len());
        self.layers.insert(insert_at, Layer::new(name, RgbaImage::new(w, h)));
        self.active = insert_at;
    }

    pub(super) fn duplicate_active(&mut self) {
        let src = self.active_layer().clone();
        let name = format!("{} copy", src.name);
        let insert_at = (self.active + 1).min(self.layers.len());
        self.layers.insert(insert_at, Layer { name, ..src });
        self.active = insert_at;
    }

    pub(super) fn delete_active(&mut self) -> bool {
        if self.layers.len() <= 1 {
            return false;
        }
        self.layers.remove(self.active);
        if self.active >= self.layers.len() {
            self.active = self.layers.len() - 1;
        }
        true
    }

    pub(super) fn move_up(&mut self) -> bool {
        if self.active + 1 >= self.layers.len() {
            return false;
        }
        self.layers.swap(self.active, self.active + 1);
        self.active += 1;
        true
    }

    pub(super) fn move_down(&mut self) -> bool {
        if self.active == 0 {
            return false;
        }
        self.layers.swap(self.active, self.active - 1);
        self.active -= 1;
        true
    }

    pub(super) fn merge_down(&mut self) -> bool {
        if self.active == 0 {
            return false;
        }
        let top = self.layers.remove(self.active);
        self.active -= 1;
        let dst = &mut self.layers[self.active];
        let merged = composite_pair(&dst.image, dst.visible, dst.opacity, &top);
        dst.image = merged;
        dst.visible = true;
        dst.opacity = 100;
        dst.blend = BlendMode::Normal;
        true
    }

    pub(super) fn flatten(&mut self) {
        let merged = self.composite();
        self.layers = vec![Layer::new("Background", merged)];
        self.active = 0;
        self.next_num = 2;
    }

    /// Apply a canvas-wide transform (flip, rotate, resize, scale) to every layer.
    pub(super) fn transform_all(&mut self, f: impl Fn(&RgbaImage) -> RgbaImage) {
        for layer in &mut self.layers {
            layer.image = f(&layer.image);
        }
    }

    /// Total raw pixel memory used across all layers.
    pub(super) fn byte_len(&self) -> usize {
        self.layers.iter().map(|l| l.image.as_raw().len()).sum()
    }

    /// Composite all visible layers bottom-to-top into a single RGBA image.
    pub(super) fn composite(&self) -> RgbaImage {
        let (w, h) = self.dimensions();
        if self.layers.len() == 1 {
            let l = &self.layers[0];
            if !l.visible || l.opacity == 0 {
                return RgbaImage::new(w, h);
            }
            if l.opacity >= 100 {
                return l.image.clone();
            }
        }
        let mut out = RgbaImage::new(w, h);
        for layer in &self.layers {
            if !layer.visible || layer.opacity == 0 {
                continue;
            }
            blend_into(&mut out, layer);
        }
        out
    }
}

fn composite_pair(base: &RgbaImage, base_visible: bool, base_opacity: u8, top: &Layer) -> RgbaImage {
    let mut out = RgbaImage::new(base.width(), base.height());
    if base_visible && base_opacity > 0 {
        let b = Layer { name: String::new(), image: base.clone(), visible: true, opacity: base_opacity, blend: BlendMode::Normal };
        blend_into(&mut out, &b);
    }
    if top.visible && top.opacity > 0 {
        blend_into(&mut out, top);
    }
    out
}

fn blend_channel(b: f32, s: f32, mode: BlendMode) -> f32 {
    match mode {
        BlendMode::Normal => s,
        BlendMode::Multiply => b * s,
        BlendMode::Screen => 1.0 - (1.0 - b) * (1.0 - s),
        BlendMode::Overlay => {
            if b < 0.5 {
                2.0 * b * s
            } else {
                1.0 - 2.0 * (1.0 - b) * (1.0 - s)
            }
        }
        BlendMode::Darken => b.min(s),
        BlendMode::Lighten => b.max(s),
        BlendMode::Difference => (b - s).abs(),
    }
}

/// Composite `src` onto `dst` using `opacity` (0..=100) and `mode`.
pub(in crate::ui::tools_more) fn blend_image(dst: &mut RgbaImage, src: &RgbaImage, opacity: u8, mode: BlendMode) {
    let opacity = opacity.min(100) as f32 / 100.0;
    if opacity <= 0.0 {
        return;
    }
    let (w, h) = (dst.width().min(src.width()), dst.height().min(src.height()));
    for y in 0..h {
        for x in 0..w {
            let sp = src.get_pixel(x, y).0;
            let sa = (sp[3] as f32 / 255.0) * opacity;
            if sa <= 0.0 {
                continue;
            }
            let dp = dst.get_pixel(x, y).0;
            let da = dp[3] as f32 / 255.0;
            let out_a = sa + da * (1.0 - sa);
            if out_a <= 0.0 {
                dst.put_pixel(x, y, Rgba([0, 0, 0, 0]));
                continue;
            }
            let mut out = [0u8; 4];
            for c in 0..3 {
                let sc = sp[c] as f32 / 255.0;
                let dc = dp[c] as f32 / 255.0;
                let blended = if da > 0.0 { blend_channel(dc, sc, mode) } else { sc };
                // Standard Porter-Duff src-over with blend applied where destination exists.
                let num = sa * ((1.0 - da) * sc + da * blended) + da * (1.0 - sa) * dc;
                out[c] = ((num / out_a).clamp(0.0, 1.0) * 255.0).round() as u8;
            }
            out[3] = (out_a.clamp(0.0, 1.0) * 255.0).round() as u8;
            dst.put_pixel(x, y, Rgba(out));
        }
    }
}

fn blend_into(dst: &mut RgbaImage, layer: &Layer) {
    blend_image(dst, &layer.image, layer.opacity, layer.blend);
}

/// Memory-bounded undo/redo stack for full `LayerStack` snapshots.
#[derive(Default)]
pub(super) struct LayerHistory {
    undo: Vec<LayerStack>,
    redo: Vec<LayerStack>,
}

impl LayerHistory {
    const MAX_BYTES: usize = 512 << 20;

    pub(super) fn push(&mut self, stack: LayerStack) {
        self.push_within(stack, Self::MAX_BYTES);
    }

    fn push_within(&mut self, stack: LayerStack, max_bytes: usize) {
        self.redo.clear();
        self.undo.push(stack);
        let mut bytes = 0usize;
        let keep = self
            .undo
            .iter()
            .rev()
            .take(200)
            .take_while(|s| {
                bytes += s.byte_len();
                bytes <= max_bytes
            })
            .count()
            .max(1);
        self.undo.drain(..self.undo.len().saturating_sub(keep));
    }

    pub(super) fn drop_last(&mut self) {
        self.undo.pop();
    }

    pub(super) fn undo(&mut self, current: &mut LayerStack) -> bool {
        Self::swap(&mut self.undo, &mut self.redo, current)
    }

    pub(super) fn redo(&mut self, current: &mut LayerStack) -> bool {
        Self::swap(&mut self.redo, &mut self.undo, current)
    }

    fn swap(from: &mut Vec<LayerStack>, to: &mut Vec<LayerStack>, current: &mut LayerStack) -> bool {
        let Some(prev) = from.pop() else {
            return false;
        };
        to.push(std::mem::replace(current, prev));
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn solid(w: u32, h: u32, c: [u8; 4]) -> RgbaImage {
        RgbaImage::from_pixel(w, h, Rgba(c))
    }

    #[test]
    fn layer_stack_add_reorder_merge_flatten_and_delete() {
        let mut stack = LayerStack::single("Base", solid(4, 4, [255, 0, 0, 255]));
        assert!(!stack.delete_active(), "cannot delete last layer");
        stack.add_blank();
        assert_eq!(stack.layers.len(), 2);
        assert_eq!(stack.active, 1);
        stack.active_image_mut().put_pixel(1, 1, Rgba([0, 0, 255, 255]));
        let comp = stack.composite();
        assert_eq!(comp.get_pixel(0, 0).0, [255, 0, 0, 255]);
        assert_eq!(comp.get_pixel(1, 1).0, [0, 0, 255, 255]);

        // Hiding top layer reveals base underneath.
        stack.active_layer_mut().visible = false;
        assert_eq!(stack.composite().get_pixel(1, 1).0, [255, 0, 0, 255]);
        stack.active_layer_mut().visible = true;

        // Reorder down/up works.
        assert!(stack.move_down());
        assert_eq!(stack.active, 0);
        assert!(!stack.move_down());
        assert_eq!(stack.composite().get_pixel(1, 1).0, [255, 0, 0, 255], "opaque base covers lower layer");
        assert!(stack.move_up());
        assert_eq!(stack.active, 1);

        // Duplicate + merge down + flatten.
        stack.duplicate_active();
        assert_eq!(stack.layers.len(), 3);
        assert!(stack.merge_down());
        assert_eq!(stack.layers.len(), 2);
        stack.flatten();
        assert_eq!(stack.layers.len(), 1);
        assert_eq!(stack.composite().get_pixel(1, 1).0, [0, 0, 255, 255]);
        assert!(!stack.delete_active());
    }

    #[test]
    fn blend_modes_and_opacity() {
        let mut stack = LayerStack::single("Base", solid(2, 2, [200, 100, 50, 255]));
        stack.add_blank();
        *stack.active_image_mut() = solid(2, 2, [100, 200, 50, 255]);
        stack.active_layer_mut().blend = BlendMode::Multiply;
        let p = stack.composite().get_pixel(0, 0).0;
        assert!((p[0] as i32 - 78).abs() <= 1, "multiply r={}", p[0]);

        stack.active_layer_mut().blend = BlendMode::Difference;
        let d = stack.composite().get_pixel(0, 0).0;
        assert_eq!(d, [100, 100, 0, 255]);

        stack.active_layer_mut().blend = BlendMode::Normal;
        stack.active_layer_mut().opacity = 50;
        let h = stack.composite().get_pixel(0, 0).0;
        assert!((h[0] as i32 - 150).abs() <= 1 && h[3] == 255);
    }

    #[test]
    fn layer_history_undo_redo_and_limit() {
        let mut s = LayerStack::single("Base", solid(4, 4, [1, 0, 0, 255]));
        let mut h = LayerHistory::default();
        h.push(s.clone());
        s.add_blank();
        assert!(h.undo(&mut s));
        assert_eq!(s.layers.len(), 1);
        assert!(h.redo(&mut s));
        assert_eq!(s.layers.len(), 2);
        for _ in 0..10 {
            h.push_within(LayerStack::single("B", solid(4, 4, [2, 0, 0, 255])), 128);
        }
        assert_eq!(h.undo.len(), 2);
    }
}
