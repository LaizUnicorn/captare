//! Animation timeline and animated GIF export for the Pixel Editor.
//! Pure logic (no UI) so frame management, onion-skinning, and GIF encoding are unit-tested.

use std::io::Cursor;

use anyhow::{Context, Result};
use image::codecs::gif::{GifEncoder, Repeat};
use image::{Delay, Frame as GifFrame, RgbaImage};

use super::layers::LayerStack;

pub(super) const DEFAULT_DELAY_MS: u32 = 100;
pub(super) const MIN_DELAY_MS: u32 = 20;
pub(super) const MAX_DELAY_MS: u32 = 2000;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Frame {
    pub(super) layers: LayerStack,
    pub(super) delay_ms: u32,
}

impl Frame {
    pub(super) fn new(layers: LayerStack, delay_ms: u32) -> Self {
        Self { layers, delay_ms: delay_ms.clamp(MIN_DELAY_MS, MAX_DELAY_MS) }
    }
}

/// Ordered sequence of animation frames, each holding a full `LayerStack`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Timeline {
    pub(super) frames: Vec<Frame>,
    pub(super) current: usize,
}

impl Timeline {
    pub(super) fn single(layers: LayerStack) -> Self {
        Self { frames: vec![Frame::new(layers, DEFAULT_DELAY_MS)], current: 0 }
    }

    pub(super) fn len(&self) -> usize {
        self.frames.len()
    }

    pub(super) fn current_delay_ms(&self) -> u32 {
        self.frames.get(self.current).map_or(DEFAULT_DELAY_MS, |f| f.delay_ms)
    }

    pub(super) fn set_current_delay_ms(&mut self, ms: u32) {
        if let Some(f) = self.frames.get_mut(self.current) {
            f.delay_ms = ms.clamp(MIN_DELAY_MS, MAX_DELAY_MS);
        }
    }

    /// Save the active editor `LayerStack` back into the current frame slot.
    pub(super) fn store_current(&mut self, layers: LayerStack) {
        if let Some(f) = self.frames.get_mut(self.current) {
            f.layers = layers;
        }
    }

    /// Switch to `idx`, storing `current_layers` into the old slot and returning the new slot's layers.
    pub(super) fn switch_to(&mut self, idx: usize, current_layers: LayerStack) -> Option<LayerStack> {
        if idx >= self.frames.len() || idx == self.current {
            return None;
        }
        self.store_current(current_layers);
        self.current = idx;
        Some(self.frames[idx].layers.clone())
    }

    /// Add a blank frame immediately after the current frame and return its layers.
    pub(super) fn add_blank(&mut self, current_layers: LayerStack) -> LayerStack {
        let (w, h) = current_layers.dimensions();
        let delay = self.current_delay_ms();
        self.store_current(current_layers);
        let blank = LayerStack::single("Layer 1", RgbaImage::new(w, h));
        let insert_at = (self.current + 1).min(self.frames.len());
        self.frames.insert(insert_at, Frame::new(blank.clone(), delay));
        self.current = insert_at;
        blank
    }

    /// Duplicate the current frame (all layers + delay) immediately after it and return its layers.
    pub(super) fn duplicate_current(&mut self, current_layers: LayerStack) -> LayerStack {
        let delay = self.current_delay_ms();
        self.store_current(current_layers.clone());
        let insert_at = (self.current + 1).min(self.frames.len());
        self.frames.insert(insert_at, Frame::new(current_layers.clone(), delay));
        self.current = insert_at;
        current_layers
    }

    /// Delete the current frame (keeps at least 1 frame) and return the new current frame's layers.
    pub(super) fn delete_current(&mut self) -> Option<LayerStack> {
        if self.frames.len() <= 1 {
            return None;
        }
        self.frames.remove(self.current);
        if self.current >= self.frames.len() {
            self.current = self.frames.len() - 1;
        }
        Some(self.frames[self.current].layers.clone())
    }

    pub(super) fn move_prev(&mut self, current_layers: LayerStack) -> bool {
        if self.current == 0 {
            return false;
        }
        self.store_current(current_layers);
        self.frames.swap(self.current, self.current - 1);
        self.current -= 1;
        true
    }

    pub(super) fn move_next(&mut self, current_layers: LayerStack) -> bool {
        if self.current + 1 >= self.frames.len() {
            return false;
        }
        self.store_current(current_layers);
        self.frames.swap(self.current, self.current + 1);
        self.current += 1;
        true
    }

    /// Composited previous frame for onion-skinning (`None` on frame 0).
    pub(super) fn onion_image(&self) -> Option<RgbaImage> {
        if self.current == 0 {
            return None;
        }
        self.frames.get(self.current - 1).map(|f| f.layers.composite())
    }

    /// Apply a canvas-wide transform to every inactive frame (active frame is transformed by the caller).
    pub(super) fn transform_inactive(&mut self, f: impl Fn(&RgbaImage) -> RgbaImage) {
        for (i, frame) in self.frames.iter_mut().enumerate() {
            if i != self.current {
                frame.layers.transform_all(&f);
            }
        }
    }

    /// Composite all frames (using `current_layers` for the active frame) for GIF export.
    pub(super) fn export_frames(&self, current_layers: &LayerStack) -> Vec<(RgbaImage, u32)> {
        self.frames
            .iter()
            .enumerate()
            .map(|(i, f)| {
                let img = if i == self.current { current_layers.composite() } else { f.layers.composite() };
                (img, f.delay_ms)
            })
            .collect()
    }
}

/// Encode RGBA frames `(image, delay_ms)` into an infinitely looping animated GIF.
pub(super) fn encode_gif(frames: &[(RgbaImage, u32)]) -> Result<Vec<u8>> {
    let mut buf = Vec::new();
    {
        let mut enc = GifEncoder::new_with_speed(Cursor::new(&mut buf), 10);
        enc.set_repeat(Repeat::Infinite).context("GIF repeat header")?;
        for (img, delay_ms) in frames {
            let delay = Delay::from_numer_denom_ms((*delay_ms).max(MIN_DELAY_MS), 1);
            let frame = GifFrame::from_parts(img.clone(), 0, 0, delay);
            enc.encode_frame(frame).context("encoding GIF frame")?;
        }
    }
    Ok(buf)
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{AnimationDecoder, Rgba};

    fn solid(w: u32, h: u32, c: [u8; 4]) -> LayerStack {
        LayerStack::single("Layer 1", RgbaImage::from_pixel(w, h, Rgba(c)))
    }

    #[test]
    fn timeline_add_duplicate_switch_reorder_delete_and_onion() {
        let mut tl = Timeline::single(solid(4, 4, [255, 0, 0, 255]));
        assert!(tl.delete_current().is_none(), "must keep at least 1 frame");
        assert!(tl.onion_image().is_none());

        let cur = tl.frames[0].layers.clone();
        let blank = tl.add_blank(cur);
        assert_eq!(tl.len(), 2);
        assert_eq!(tl.current, 1);
        assert_eq!(tl.onion_image().unwrap().get_pixel(0, 0).0, [255, 0, 0, 255]);

        let dup = tl.duplicate_current(blank);
        assert_eq!(tl.len(), 3);
        assert_eq!(tl.current, 2);

        tl.set_current_delay_ms(250);
        assert_eq!(tl.current_delay_ms(), 250);
        assert!(tl.move_prev(dup.clone()));
        assert_eq!(tl.current, 1);
        assert_eq!(tl.current_delay_ms(), 250);
        assert!(tl.move_next(dup.clone()));
        assert_eq!(tl.current, 2);

        let back = tl.switch_to(0, dup).unwrap();
        assert_eq!(back.composite().get_pixel(0, 0).0, [255, 0, 0, 255]);

        assert!(tl.delete_current().is_some());
        assert_eq!(tl.len(), 2);
    }

    #[test]
    fn encodes_valid_multi_frame_gif() {
        let frames = vec![
            (RgbaImage::from_pixel(8, 8, Rgba([255, 0, 0, 255])), 100),
            (RgbaImage::from_pixel(8, 8, Rgba([0, 0, 255, 255])), 150),
        ];
        let bytes = encode_gif(&frames).unwrap();
        assert_eq!(&bytes[..6], b"GIF89a");
        let dec = image::codecs::gif::GifDecoder::new(Cursor::new(bytes)).unwrap();
        let out: Vec<_> = dec.into_frames().collect_frames().unwrap();
        assert_eq!(out.len(), 2);
    }
}
