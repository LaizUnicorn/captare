//! Multi-selection and the Edit menu's shape operations: delete, duplicate, layer
//! order, copy / cut / paste of shapes, nudging and keyboard resizing.

use std::sync::Mutex;

use super::*;

/// Shapes copied with Ctrl+C / Ctrl+X, shared between editor windows. They are also
/// put on the system clipboard as JSON text with this prefix.
static SHAPE_CLIPBOARD: Mutex<Option<ShapeClip>> = Mutex::new(None);
const CLIP_PREFIX: &str = "captare-shapes:";

/// How far (screen pixels) a click may miss a shape and still pick it.
const HIT_SLOP: f32 = 6.0;

/// Copied shapes and the image they were copied from.
struct ShapeClip {
    /// The image the shapes were copied from (held weakly: only to tell it apart).
    source: std::sync::Weak<RgbaImage>,
    /// The shapes as they were.
    shapes: Vec<Shape>,
    /// The same shapes not tied to that image (cloned areas turned into pictures),
    /// for pasting into another image.
    detached: Vec<Shape>,
    /// The JSON put on the system clipboard (of `detached`).
    json: String,
}

impl ShapeClip {
    /// The shapes to paste into an editor showing `base`.
    fn shapes_for(&self, base: &Arc<RgbaImage>) -> Vec<Shape> {
        if std::sync::Weak::ptr_eq(&self.source, &Arc::downgrade(base)) { self.shapes.clone() } else { self.detached.clone() }
    }
}

/// New order of `n` items after moving the `sel` indices one step / all the way.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Order {
    Top,
    Up,
    Down,
    Bottom,
}

/// Permutation (new position → old index) for an ordering command. Selected items
/// keep their relative order (ShareX "Bring to front / forward, Send backward / to back").
pub(super) fn reorder_indices(n: usize, sel: &[usize], order: Order) -> Vec<usize> {
    let is_sel = |i: &usize| sel.contains(i);
    let mut v: Vec<usize> = (0..n).collect();
    match order {
        Order::Top => {
            v.retain(|i| !is_sel(i));
            v.extend((0..n).filter(is_sel));
        }
        Order::Bottom => {
            let mut s: Vec<usize> = (0..n).filter(is_sel).collect();
            s.extend((0..n).filter(|i| !is_sel(i)));
            v = s;
        }
        Order::Up => {
            for p in (0..n.saturating_sub(1)).rev() {
                if is_sel(&v[p]) && !is_sel(&v[p + 1]) {
                    v.swap(p, p + 1);
                }
            }
        }
        Order::Down => {
            for p in 1..n {
                if is_sel(&v[p]) && !is_sel(&v[p - 1]) {
                    v.swap(p, p - 1);
                }
            }
        }
    }
    v
}

impl Editor {
    pub(super) fn is_selected(&self, i: usize) -> bool {
        self.sel.contains(&i)
    }

    pub(super) fn select_only(&mut self, i: usize) {
        self.sel = vec![i];
    }

    pub(super) fn toggle_selected(&mut self, i: usize) {
        if let Some(p) = self.sel.iter().position(|j| *j == i) {
            self.sel.remove(p);
        } else {
            self.sel.push(i);
        }
    }

    pub(super) fn select_all(&mut self) {
        self.sel = (0..self.doc.shapes.len()).collect();
    }

    /// Shapes whose bounds intersect the image rectangle `a`-`b`.
    pub(super) fn shapes_in(&self, a: IPoint, b: IPoint) -> Vec<usize> {
        let (x0, y0, x1, y1) = (a.x.min(b.x), a.y.min(b.y), a.x.max(b.x), a.y.max(b.y));
        self.doc
            .shapes
            .iter()
            .enumerate()
            .filter(|(_, s)| {
                let r = s.bounds();
                (r.x as f32) < x1 && (r.right() as f32) > x0 && (r.y as f32) < y1 && (r.bottom() as f32) > y0
            })
            .map(|(i, _)| i)
            .collect()
    }

    /// Renumber steps after anything that adds, removes or reorders shapes.
    pub(super) fn renumber(&mut self) {
        self.doc.renumber_steps(self.prefs.step_start);
    }

    pub(super) fn delete_selected(&mut self, cx: &mut Context<Self>) {
        self.finish_text(cx);
        if self.sel.is_empty() {
            return;
        }
        self.push_undo();
        did!("editor: deleting {} shape(s)", self.sel.len());
        let mut idx = std::mem::take(&mut self.sel);
        idx.sort_unstable();
        idx.dedup();
        for i in idx.into_iter().rev() {
            if i < self.doc.shapes.len() {
                self.doc.shapes.remove(i);
            }
        }
        self.renumber();
        self.commit(cx);
    }

    /// The topmost shape under image point `p`, allowing a miss of a few screen pixels
    /// at the current zoom.
    pub(super) fn shape_under(&self, p: IPoint) -> Option<usize> {
        let zoom = if self.last_zoom > 0.0 { self.last_zoom } else { 1.0 };
        self.doc.shape_at_within(p, HIT_SLOP / zoom)
    }

    /// Delete the topmost shape under `p` (ShareX: right-click).
    pub(super) fn delete_at(&mut self, p: IPoint, cx: &mut Context<Self>) -> bool {
        self.finish_text(cx);
        let Some(i) = self.shape_under(p) else {
            return false;
        };
        self.push_undo();
        self.doc.shapes.remove(i);
        self.sel.clear();
        self.renumber();
        self.commit(cx);
        true
    }

    pub(super) fn clear_all(&mut self, cx: &mut Context<Self>) {
        self.finish_text(cx);
        if !self.doc.shapes.is_empty() {
            self.push_undo();
            self.doc.shapes.clear();
            self.sel.clear();
            self.commit(cx);
        }
    }

    pub(super) fn reorder(&mut self, order: Order, cx: &mut Context<Self>) {
        self.finish_text(cx);
        let n = self.doc.shapes.len();
        if self.sel.is_empty() || n < 2 {
            return;
        }
        let perm = reorder_indices(n, &self.sel, order);
        if perm.iter().enumerate().all(|(i, j)| i == *j) {
            return;
        }
        self.push_undo();
        let old = std::mem::take(&mut self.doc.shapes);
        let mut slots: Vec<Option<Shape>> = old.into_iter().map(Some).collect();
        self.doc.shapes = perm.iter().filter_map(|j| slots[*j].take()).collect();
        self.sel = self.sel.iter().filter_map(|s| perm.iter().position(|j| j == s)).collect();
        self.renumber();
        self.commit(cx);
    }

    fn fresh_ids(&mut self, shapes: &mut [Shape]) {
        for s in shapes {
            s.id = self.next_id;
            self.next_id += 1;
        }
    }

    /// Append copies of `shapes` offset by (`dx`, `dy`) and select them.
    fn insert_copies(&mut self, mut shapes: Vec<Shape>, dx: f32, dy: f32, cx: &mut Context<Self>) {
        if shapes.is_empty() {
            return;
        }
        self.push_undo();
        self.fresh_ids(&mut shapes);
        let first = self.doc.shapes.len();
        for mut s in shapes {
            s.translate(dx, dy);
            self.doc.shapes.push(s);
        }
        self.sel = (first..self.doc.shapes.len()).collect();
        self.renumber();
        self.commit(cx);
    }

    fn selected_shapes(&self) -> Vec<Shape> {
        let mut idx = self.sel.clone();
        idx.sort_unstable();
        idx.iter().filter_map(|i| self.doc.shapes.get(*i).cloned()).collect()
    }

    pub(super) fn duplicate(&mut self, cx: &mut Context<Self>) {
        self.finish_text(cx);
        let shapes = self.selected_shapes();
        self.insert_copies(shapes, 12.0, 12.0, cx);
    }

    /// Copy the selected shapes (Ctrl+C with a selection). Returns false when nothing
    /// is selected.
    pub(super) fn copy_shapes(&mut self) -> bool {
        let shapes = self.selected_shapes();
        if shapes.is_empty() {
            return false;
        }
        // Cloned areas show this image's pixels: elsewhere they paste as pictures.
        let detached: Vec<Shape> = shapes.iter().map(|s| self.doc.detached(s)).collect();
        let json = serde_json::to_string(&detached).unwrap_or_default();
        if !json.is_empty() {
            let text = format!("{CLIP_PREFIX}{json}");
            std::thread::spawn(move || {
                if let Err(e) = captare_capture::clipboard::set_text(text) {
                    log::debug!("shape clipboard: {e:#}");
                }
            });
        }
        if let Ok(mut c) = SHAPE_CLIPBOARD.lock() {
            *c = Some(ShapeClip { source: Arc::downgrade(&self.doc.base), shapes, detached, json });
        }
        true
    }

    pub(super) fn cut_shapes(&mut self, cx: &mut Context<Self>) {
        if self.copy_shapes() {
            self.delete_selected(cx);
        }
    }

    /// Paste shapes copied from an editor (system clipboard JSON, else the in-process
    /// copy). Returns false when `text` is not a shape clipboard.
    pub(super) fn paste_shapes_text(&mut self, text: &str, cx: &mut Context<Self>) -> bool {
        let Some(json) = text.strip_prefix(CLIP_PREFIX) else {
            return false;
        };
        self.finish_text(cx);
        // Our own copy: pasted back into the same image, cloned areas stay clones.
        let own = SHAPE_CLIPBOARD.lock().ok().and_then(|c| c.as_ref().filter(|c| c.json == json).map(|c| c.shapes_for(&self.doc.base)));
        let shapes = match own {
            Some(s) => s,
            // Another program's copy, already without cloned areas.
            None => match serde_json::from_str::<Vec<Shape>>(json) {
                Ok(s) => s,
                Err(_) => return false,
            },
        };
        self.insert_copies(shapes, 16.0, 16.0, cx);
        true
    }

    /// Paste from the in-process shape clipboard (used when the system clipboard
    /// cannot be read).
    pub(super) fn paste_shapes_local(&mut self, cx: &mut Context<Self>) -> bool {
        let shapes = SHAPE_CLIPBOARD.lock().ok().and_then(|c| c.as_ref().map(|c| c.shapes_for(&self.doc.base))).unwrap_or_default();
        if shapes.is_empty() {
            return false;
        }
        self.finish_text(cx);
        self.insert_copies(shapes, 16.0, 16.0, cx);
        true
    }

    /// Arrow keys: move the selection; with Ctrl grow/shrink from the bottom-right,
    /// with Alt from the top-left (ShareX).
    pub(super) fn nudge(&mut self, dx: f32, dy: f32, resize: Option<bool>, cx: &mut Context<Self>) {
        if self.sel.is_empty() {
            return;
        }
        self.push_undo_coalesced("nudge");
        for &i in &self.sel {
            let Some(s) = self.doc.shapes.get_mut(i) else {
                continue;
            };
            match resize {
                None => s.translate(dx, dy),
                Some(bottom_right) => {
                    if matches!(s.kind, ShapeKind::Line | ShapeKind::Arrow { .. }) {
                        let (h, p) = if bottom_right { (Handle::End, s.end) } else { (Handle::Start, s.start) };
                        s.drag_handle(h, IPoint::new(p.x + dx, p.y + dy), false);
                    } else if let Some((h, p)) = s.handles().into_iter().find(|(h, _)| *h == if bottom_right { Handle::BottomRight } else { Handle::TopLeft }) {
                        s.drag_handle(h, IPoint::new(p.x + dx, p.y + dy), false);
                    } else {
                        // Fixed-size shapes (text, steps): font size.
                        let d = if bottom_right { dx + dy } else { -(dx + dy) };
                        s.style.font_size = (s.style.font_size + d).clamp(6.0, 400.0);
                    }
                }
            }
        }
        self.commit(cx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reorder_permutations() {
        assert_eq!(reorder_indices(4, &[1], Order::Top), vec![0, 2, 3, 1]);
        assert_eq!(reorder_indices(4, &[2], Order::Bottom), vec![2, 0, 1, 3]);
        assert_eq!(reorder_indices(4, &[1], Order::Up), vec![0, 2, 1, 3]);
        assert_eq!(reorder_indices(4, &[1], Order::Down), vec![1, 0, 2, 3]);
        // Multiple: keep relative order; blocked items don't jump over each other.
        assert_eq!(reorder_indices(5, &[0, 2], Order::Top), vec![1, 3, 4, 0, 2]);
        assert_eq!(reorder_indices(4, &[2, 3], Order::Up), vec![0, 1, 2, 3]);
        assert_eq!(reorder_indices(4, &[0, 2], Order::Up), vec![1, 0, 3, 2]);
        assert_eq!(reorder_indices(3, &[0, 1], Order::Down), vec![0, 1, 2]);
        assert_eq!(reorder_indices(0, &[], Order::Top), Vec::<usize>::new());
    }
}
