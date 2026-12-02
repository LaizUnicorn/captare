//! Snapshot-based undo/redo.

use super::*;

#[derive(Clone)]
struct Snapshot {
    shapes: Vec<Shape>,
    crop: Option<Rect>,
    canvas_padding: u32,
    canvas_color: Rgba,
}

impl Snapshot {
    fn of(d: &Document) -> Snapshot {
        Snapshot { shapes: d.shapes.clone(), crop: d.crop, canvas_padding: d.canvas_padding, canvas_color: d.canvas_color }
    }
    fn restore(self, d: &mut Document) {
        d.shapes = self.shapes;
        d.crop = self.crop;
        d.canvas_padding = self.canvas_padding;
        d.canvas_color = self.canvas_color;
    }
}

/// Snapshot-based undo/redo. Call [`UndoStack::push`] *before* modifying the document.
#[derive(Default)]
pub struct UndoStack {
    undo: Vec<Snapshot>,
    redo: Vec<Snapshot>,
}

const UNDO_LIMIT: usize = 200;

impl UndoStack {
    pub fn new() -> UndoStack {
        UndoStack::default()
    }
    pub fn push(&mut self, doc: &Document) {
        self.undo.push(Snapshot::of(doc));
        if self.undo.len() > UNDO_LIMIT {
            self.undo.remove(0);
        }
        self.redo.clear();
    }
    pub fn undo(&mut self, doc: &mut Document) -> bool {
        let Some(s) = self.undo.pop() else { return false };
        self.redo.push(Snapshot::of(doc));
        s.restore(doc);
        true
    }
    pub fn redo(&mut self, doc: &mut Document) -> bool {
        let Some(s) = self.redo.pop() else { return false };
        self.undo.push(Snapshot::of(doc));
        s.restore(doc);
        true
    }
    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }
    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }
    pub fn clear(&mut self) {
        self.undo.clear();
        self.redo.clear();
    }
}
