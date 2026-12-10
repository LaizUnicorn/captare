//! Live editing previews that match the export exactly.
//!
//! When a drag starts, everything except the edited shapes is rendered once (in the
//! background, at the on-screen resolution) as the *under* layer. Each pointer move then
//! renders only the edited shapes over that layer into a small patch, clipped to the
//! visible area, with the same renderer as the export. At most one patch render is in
//! flight; moves that arrive meanwhile are coalesced into the next one.

use captare_image::annotate::{Patch, Pixmap};

use super::*;

pub(super) struct Live {
    /// Output pixels per image pixel of the under layer and patches.
    pub(super) scale: f32,
    under: Option<Arc<Pixmap>>,
    pub(super) under_img: Option<Arc<RenderImage>>,
    /// Latest patch: output-pixel rect at `scale` and its texture.
    pub(super) patch: Option<(captare_core::Rect, Arc<RenderImage>)>,
    busy: bool,
    dirty: bool,
    /// The drag is over; drop the preview once the committed render arrives.
    pub(super) ended: bool,
    token: u64,
}

/// The longest side of a picture the graphics card takes as one texture (Direct3D 11).
/// A longer one, such as a scrolling capture, would not be shown at all.
const MAX_TEXTURE: u32 = 16384;

/// Huge images render at half size, and any image small enough for one texture.
fn display_scale(base: (u32, u32), output: (u32, u32)) -> f32 {
    let half: f32 = if base.0 as u64 * base.1 as u64 > 16_000_000 { 0.5 } else { 1.0 };
    half.min(MAX_TEXTURE as f32 / output.0.max(output.1).max(1) as f32)
}

static TOKEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

fn patch_image(p: Patch) -> (captare_core::Rect, Arc<RenderImage>) {
    let rect = captare_core::Rect::new(p.x, p.y, p.pixmap.width() as i32, p.pixmap.height() as i32);
    (rect, crate::images::into_render(captare_image::from_pixmap(&p.pixmap)))
}

impl Editor {
    /// Render scale of the full composite on screen (saving always uses full size).
    pub(super) fn render_scale(&self) -> f32 {
        display_scale(self.doc.base.dimensions(), self.doc.output_size())
    }

    /// Start a live preview that hides the shapes at `skip` from the background layer.
    pub(super) fn begin_live(&mut self, skip: Vec<usize>, window: &Window, cx: &mut Context<Self>) {
        self.end_live_now();
        // Shapes above the edited ones are drawn over them in the patch, so the background
        // leaves them out too: an edited shape keeps its place in the stack.
        let skip: Vec<usize> = match skip.iter().min() {
            Some(&lo) => (lo..self.doc.shapes.len()).collect(),
            None => skip,
        };
        let device = self.effective_zoom(window.scale_factor()) * window.scale_factor();
        let scale = device.min(self.render_scale()).max(0.02);
        let token = TOKEN.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.live = Some(Live { scale, under: None, under_img: None, patch: None, busy: false, dirty: true, ended: false, token });
        let doc = self.doc.clone();
        cx.spawn(async move |this, cx| {
            let under = cx
                .background_spawn(async move {
                    let pm = doc.render_pixmap_without(scale, &skip)?;
                    let img = crate::images::into_render(captare_image::from_pixmap(&pm));
                    Some((Arc::new(pm), img))
                })
                .await;
            let _ = this.update(cx, |e, cx| {
                let Some(live) = e.live.as_mut().filter(|l| l.token == token) else {
                    return;
                };
                if let Some((pm, img)) = under {
                    live.under = Some(pm);
                    live.under_img = Some(img);
                    e.request_patch(cx);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// The shapes the patch draws, in drawing order: the edited ones and every shape above
    /// them (they would otherwise show under the edited ones until the drag ends).
    fn live_shapes(&self) -> Vec<Shape> {
        let lowest = match &self.drag {
            Some(Drag::Draw { shape, .. }) => return vec![shape.clone()],
            Some(Drag::Handle { index, .. }) => Some(*index),
            Some(Drag::Move { .. }) => self.sel.iter().min().copied(),
            _ => None,
        };
        lowest.map(|lo| self.doc.shapes.get(lo..).unwrap_or_default().to_vec()).unwrap_or_default()
    }

    /// Note that the edited shapes changed; renders a new patch when none is in flight.
    pub(super) fn request_patch(&mut self, cx: &mut Context<Self>) {
        let shapes = self.live_shapes();
        let clip = self.visible_output_rect();
        let Some(live) = self.live.as_mut() else {
            return;
        };
        live.dirty = true;
        if live.busy || live.ended || shapes.is_empty() {
            return;
        }
        let Some(under) = live.under.clone() else {
            return;
        };
        live.busy = true;
        live.dirty = false;
        let (scale, token) = (live.scale, live.token);
        let doc = self.doc.clone();
        cx.spawn(async move |this, cx| {
            let patch = cx.background_spawn(async move { doc.render_patch(&shapes, scale, &under, clip.map(|r| r.scaled(scale))).map(patch_image) }).await;
            let _ = this.update(cx, |e, cx| {
                let Some(live) = e.live.as_mut().filter(|l| l.token == token) else {
                    return;
                };
                live.busy = false;
                if let Some(old) = std::mem::replace(&mut live.patch, patch) {
                    e.stale.push(old.1);
                }
                let again = live.dirty && !live.ended;
                if again {
                    e.request_patch(cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Visible part of the output image (output pixels at scale 1), for clipping.
    fn visible_output_rect(&self) -> Option<VisRect> {
        let zoom = self.last_zoom;
        if zoom <= 0.0 {
            return None;
        }
        let r = self.image_rect(zoom);
        let vis = r.intersect(&self.canvas);
        if vis.size.width <= px(0.0) || vis.size.height <= px(0.0) {
            return Some(VisRect { x: 0.0, y: 0.0, w: 0.0, h: 0.0 });
        }
        Some(VisRect {
            x: f32::from(vis.origin.x - r.origin.x) / zoom,
            y: f32::from(vis.origin.y - r.origin.y) / zoom,
            w: f32::from(vis.size.width) / zoom,
            h: f32::from(vis.size.height) / zoom,
        })
    }

    /// Release the preview immediately (cancelled drags, new previews).
    pub(super) fn end_live_now(&mut self) {
        if let Some(l) = self.live.take() {
            self.stale.extend(l.under_img);
            self.stale.extend(l.patch.map(|p| p.1));
        }
    }

    /// The drag finished and was committed: keep showing the preview until the new
    /// composite is ready (avoids flashing the stale one).
    pub(super) fn finish_live(&mut self) {
        match self.live.as_mut() {
            Some(l) if l.under_img.is_some() => l.ended = true,
            _ => self.end_live_now(),
        }
    }
}

/// A rectangle in output pixels at scale 1 (fractional).
#[derive(Clone, Copy, Debug)]
pub(super) struct VisRect {
    x: f32,
    y: f32,
    w: f32,
    h: f32,
}

impl VisRect {
    fn scaled(self, s: f32) -> captare_core::Rect {
        let x0 = (self.x * s).floor() as i32 - 1;
        let y0 = (self.y * s).floor() as i32 - 1;
        let x1 = ((self.x + self.w) * s).ceil() as i32 + 1;
        let y1 = ((self.y + self.h) * s).ceil() as i32 + 1;
        captare_core::Rect::new(x0, y0, (x1 - x0).max(0), (y1 - y0).max(0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shown_images_fit_one_texture() {
        assert_eq!(display_scale((1920, 1080), (1920, 1080)), 1.0);
        assert_eq!(display_scale((8000, 4000), (8000, 4000)), 0.5);
        for (w, h) in [(800, 17000), (1200, 40000), (30001, 90), (800, 60000)] {
            let s = display_scale((w, h), (w, h));
            assert!((w.max(h) as f32 * s).round() as u32 <= MAX_TEXTURE, "{w}x{h} at {s}");
        }
        // The canvas around the image counts too.
        assert!(display_scale((100, 16000), (1100, 17000)) < 1.0);
    }
}
