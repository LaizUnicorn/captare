//! Exact live drawing while a shape is drawn, moved or reshaped.
//!
//! The same scheme as the editor's: during the drag each monitor's composite leaves the
//! edited shape out (rendered once), and every pointer move renders only that shape over
//! it into a small patch with the export's own renderer. So a bent arrow stays bent, a
//! blur blurs and a dashed line stays dashed while it moves, instead of an outline that
//! only looks like the shape. At most one patch per monitor is in flight; moves that
//! arrive meanwhile are folded into the next one.

use captare_image::annotate::Patch;

use super::*;

impl Session {
    /// Index of the shape a drag is editing in place (moved or reshaped).
    pub(super) fn live_index(&self) -> Option<usize> {
        match &self.adrag {
            Some(ADrag::Move { index, moved: true, .. } | ADrag::Handle { index, .. }) => Some(*index),
            _ => None,
        }
    }

    /// The shape being drawn or edited right now (global coordinates).
    pub(super) fn live_shape(&self) -> Option<Shape> {
        match &self.adrag {
            Some(ADrag::Draw(shape)) => Some(shape.clone()),
            _ => self.live_index().and_then(|i| self.shapes.get(i).cloned()),
        }
    }

    /// The shapes the composite leaves out during a drag: the edited one and every shape
    /// above it, so it stays in its place in the stack while it moves.
    pub(super) fn live_range(&self) -> std::ops::Range<usize> {
        match self.live_index() {
            Some(i) => i..self.shapes.len(),
            None => 0..0,
        }
    }

    /// What the patch draws, bottom first: the edited shape and the shapes above it (not
    /// the text being typed, which the composite leaves out too).
    fn live_shapes(&self) -> Vec<Shape> {
        let typing = self.text_edit.as_ref().and_then(|t| t.index);
        match &self.adrag {
            Some(ADrag::Draw(shape)) => vec![shape.clone()],
            _ => self.live_range().filter(|i| Some(*i) != typing).filter_map(|i| self.shapes.get(i).cloned()).collect(),
        }
    }

    /// The edited shape changed: render new patches where none is in flight.
    pub(super) fn request_patches(&mut self, cx: &mut Context<Self>) {
        if self.mode == OverlayMode::Transparent || self.closing {
            return;
        }
        for i in 0..self.layers.len().min(self.shots.len()) {
            self.request_patch_at(i, cx);
        }
    }

    pub(super) fn request_patch_at(&mut self, i: usize, cx: &mut Context<Self>) {
        let live = self.live_shapes();
        if live.is_empty() {
            return;
        }
        let shapes = shapes_for_monitor(&live, &[], &self.shots[i].monitor);
        let layer = &mut self.layers[i];
        layer.patch_dirty = true;
        layer.drop_patch_at = None;
        if shapes.is_empty() {
            // Not on this monitor (any more).
            layer.stale.extend(layer.patch.take().map(|p| p.1));
            return;
        }
        if layer.patch_busy {
            return;
        }
        // The background must be current: without the edited shape.
        let under = layer.under.clone().filter(|_| layer.rendered == layer.generation && !layer.busy);
        let Some(under) = under else {
            if !layer.busy && (layer.rendered != layer.generation || layer.under.is_none()) {
                self.kick_render(i, cx);
            }
            return;
        };
        layer.patch_busy = true;
        layer.patch_dirty = false;
        let doc = layer.doc.clone();
        cx.spawn(async move |this, cx| {
            let patch = match doc {
                Some(doc) => {
                    cx.background_spawn(async move {
                        let d = doc.lock().unwrap_or_else(|e| e.into_inner());
                        d.render_patch(&shapes, 1.0, &under, None).map(patch_image)
                    })
                    .await
                }
                None => None,
            };
            let _ = this.update(cx, |s, cx| {
                let live = s.live_shape().is_some();
                let layer = &mut s.layers[i];
                layer.patch_busy = false;
                if live {
                    if let Some(old) = std::mem::replace(&mut layer.patch, patch) {
                        layer.stale.push(old.1);
                    }
                    if layer.patch_dirty {
                        s.request_patch_at(i, cx);
                    }
                } else if let Some(p) = patch {
                    // The drag ended meanwhile: the last patch already stands in.
                    layer.stale.push(p.1);
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// The drag is over: re-render the composites with the shape, and keep each patch on
    /// screen until its monitor's new composite is there (no flash of the old one).
    pub(super) fn end_live(&mut self, cx: &mut Context<Self>) {
        self.schedule_render(cx);
        for layer in &mut self.layers {
            if layer.patch.is_none() {
                continue;
            }
            if layer.busy || layer.rendered != layer.generation {
                layer.drop_patch_at = Some(layer.generation);
            } else {
                layer.stale.extend(layer.patch.take().map(|p| p.1));
            }
        }
        cx.notify();
    }
}

fn patch_image(p: Patch) -> (Rect, Arc<RenderImage>) {
    let rect = Rect::new(p.x, p.y, p.pixmap.width() as i32, p.pixmap.height() as i32);
    (rect, crate::images::into_render(captare_image::from_pixmap(&p.pixmap)))
}
