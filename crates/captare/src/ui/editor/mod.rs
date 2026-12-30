//! Annotation editor (ShareX "Image editor").
//!
//! The document (base image + vector shapes) lives in `captare-image`. The editor shows
//! a background-rendered composite. While a shape is drawn, moved or resized, the rest
//! of the document is rendered once as a background layer and only the edited shapes
//! are re-rendered (exactly, with the export renderer) into a small patch on top; the
//! full composite is rendered again when the edit is committed.

use gpui::AppContext as _;
use std::path::PathBuf;
use std::sync::Arc;

use captare_core::effects::Rgba as CRgba;
use captare_image::annotate::{ArrowHead, ArrowStyle, BorderStyle, CursorType, Document, Handle, ImageFilter, Point as IPoint, Shape, ShapeKind, StepStyle, Style, TextAlign, Turn, VAlign};
use futures::channel::oneshot;
use gpui::Focusable as _;
use gpui::{
    App, Bounds, Context, CursorStyle, Entity, FocusHandle, KeyDownEvent, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, PathBuilder, Pixels, RenderImage,
    ScrollWheelEvent, Window, WindowOptions, canvas, div, point, prelude::*, px, size,
};
use gpui_ce_elements::editable_text::{EditableTextState, StringStorage, text_area};
use image::RgbaImage;

use crate::i18n::{n_, tr};
use crate::state::AppState;
use crate::theme::{Theme, from_core, with_alpha};
use crate::ui::widgets::fill;
use crate::ui::widgets::{ButtonKind, color_swatch, icon, icon_button, segmented, tool_button};

mod dialogs;
mod edit;
mod input;
mod live;
mod menus;
mod output;
mod panels;
mod prefs;
mod recent;
mod render;
mod selection;

use prefs::{Group, Prefs, StartMode};
pub(crate) use output::replace_file;
pub(crate) use render::{paint_live_outline, paint_preview};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Tool {
    Select,
    Rectangle,
    Ellipse,
    Freehand,
    FreehandArrow,
    Line,
    Arrow,
    TextOutline,
    TextBackground,
    Balloon,
    Step,
    Magnify,
    Sticker,
    ScreenImage,
    Emoji,
    Cursor,
    Eraser,
    Blur,
    Pixelate,
    Marker,
    Highlighter,
    Spotlight,
    Clone,
    Eyedropper,
    Crop,
    CutOut,
}

impl Tool {
    /// (tool, icon, tooltip, shortcut key), in ShareX's toolbar order with ShareX's
    /// keys; Captare-only tools use the remaining letters. `None` entries are separators.
    const ALL: &'static [Option<(Tool, &'static str, &'static str, &'static str)>] = &[
        Some((Tool::Select, "select", n_("Select & Move (M)"), "m")),
        None,
        Some((Tool::Rectangle, "rect", n_("Rectangle (R)"), "r")),
        Some((Tool::Ellipse, "ellipse", n_("Ellipse (E)"), "e")),
        Some((Tool::Freehand, "pen", n_("Freehand (F)"), "f")),
        Some((Tool::FreehandArrow, "freehand-arrow", n_("Freehand Arrow (W)"), "w")),
        Some((Tool::Line, "line", n_("Line (L)"), "l")),
        Some((Tool::Arrow, "arrow", n_("Arrow (A)"), "a")),
        Some((Tool::Highlighter, "highlighter", n_("Highlighter Pen (D)"), "d")),
        None,
        Some((Tool::TextOutline, "text-outline", n_("Text (Outline) (O)"), "o")),
        Some((Tool::TextBackground, "text", n_("Text (Background) (T)"), "t")),
        Some((Tool::Balloon, "balloon", n_("Speech Balloon (S)"), "s")),
        Some((Tool::Step, "step", n_("Step (I)"), "i")),
        Some((Tool::Magnify, "magnify", n_("Magnify (G)"), "g")),
        None,
        Some((Tool::Sticker, "image", n_("Image (File) (N)"), "n")),
        Some((Tool::ScreenImage, "screen-image", n_("Image (Screen) (J)"), "j")),
        Some((Tool::Emoji, "sticker", n_("Sticker / Emoji (Y)"), "y")),
        Some((Tool::Cursor, "cursor", n_("Cursor (U)"), "u")),
        Some((Tool::Clone, "copy", n_("Clone an Area (V)"), "v")),
        None,
        Some((Tool::Eraser, "eraser", n_("Smart Eraser (Z)"), "z")),
        Some((Tool::Blur, "blur", n_("Blur (B)"), "b")),
        Some((Tool::Pixelate, "pixelate", n_("Pixelate (P)"), "p")),
        Some((Tool::Marker, "marker", n_("Highlight (H)"), "h")),
        Some((Tool::Spotlight, "spotlight", n_("Spotlight (Q)"), "q")),
        Some((Tool::Eyedropper, "color", n_("Pick Color from Image (K)"), "k")),
        None,
        Some((Tool::Crop, "crop", n_("Crop Image (C)"), "c")),
        Some((Tool::CutOut, "cut", n_("Cut Out (X)"), "x")),
    ];

    fn key(self) -> &'static str {
        Tool::ALL.iter().flatten().find(|(t, ..)| *t == self).map(|(.., k)| *k).unwrap_or("m")
    }

    fn by_key(key: &str) -> Option<Tool> {
        Tool::ALL.iter().flatten().find(|(.., k)| *k == key).map(|(t, ..)| *t)
    }

    /// Its key with the user's own shortcuts in force.
    fn key_in(self, keys: &std::collections::BTreeMap<String, String>) -> &str {
        keys.get(self.key()).map_or(self.key(), |k| k.as_str())
    }

    fn by_key_in(key: &str, keys: &std::collections::BTreeMap<String, String>) -> Option<Tool> {
        Tool::ALL.iter().flatten().map(|(t, ..)| *t).find(|t| t.key_in(keys) == key)
    }

    /// The tooltip with the key it has now ("Crop Image (C)").
    fn tip(self, keys: &std::collections::BTreeMap<String, String>) -> gpui::SharedString {
        let tip = Tool::ALL.iter().flatten().find(|(t, ..)| *t == self).map_or("", |(_, _, tip, _)| tr(tip));
        let key = self.key_in(keys);
        match tip.rfind(['(', '（']) {
            Some(i) if key != self.key() => format!("{} ({})", tip[..i].trim_end(), key.to_uppercase()).into(),
            _ => tip.into(),
        }
    }

    /// Tools that draw a shape by dragging.
    fn shape_kind(self, number: u32, head: ArrowHead) -> Option<ShapeKind> {
        Some(match self {
            Tool::Rectangle => ShapeKind::Rectangle,
            Tool::Ellipse => ShapeKind::Ellipse,
            Tool::Line => ShapeKind::Line,
            Tool::Arrow => ShapeKind::Arrow { head, curved: false },
            Tool::Freehand => ShapeKind::Freehand { points: vec![] },
            Tool::FreehandArrow => ShapeKind::FreehandArrow { points: vec![] },
            Tool::Highlighter => ShapeKind::Highlighter { points: vec![] },
            Tool::Step => ShapeKind::Step { number },
            Tool::Blur => ShapeKind::Blur,
            Tool::Pixelate => ShapeKind::Pixelate,
            Tool::Marker => ShapeKind::Highlight,
            Tool::Magnify => ShapeKind::Magnify,
            Tool::Spotlight => ShapeKind::Spotlight,
            Tool::Eraser => ShapeKind::SmartEraser,
            _ => return None,
        })
    }

    fn is_text(self) -> bool {
        matches!(self, Tool::TextOutline | Tool::TextBackground | Tool::Balloon)
    }
}

/// Which property group a tool (or selected shape) shows in the options bar.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    Outline,
    Line,
    Arrow,
    Path,
    Text,
    Balloon,
    Step,
    Effect,
    Marker,
    Cursor,
    Image,
    Emoji,
    CutOut,
    Plain,
}

fn kind_of_tool(t: Tool) -> Kind {
    match t {
        Tool::Rectangle | Tool::Ellipse => Kind::Outline,
        Tool::Line => Kind::Line,
        Tool::Arrow => Kind::Arrow,
        Tool::Freehand | Tool::FreehandArrow | Tool::Highlighter => Kind::Path,
        Tool::TextOutline | Tool::TextBackground => Kind::Text,
        Tool::Balloon => Kind::Balloon,
        Tool::Step => Kind::Step,
        Tool::Blur | Tool::Pixelate | Tool::Magnify | Tool::Spotlight => Kind::Effect,
        Tool::Marker => Kind::Marker,
        Tool::Cursor => Kind::Cursor,
        Tool::Sticker | Tool::ScreenImage | Tool::Clone => Kind::Image,
        Tool::Emoji => Kind::Emoji,
        Tool::CutOut => Kind::CutOut,
        _ => Kind::Plain,
    }
}

fn kind_of_shape(k: &ShapeKind) -> Kind {
    match k {
        ShapeKind::Rectangle | ShapeKind::Ellipse => Kind::Outline,
        ShapeKind::Line => Kind::Line,
        ShapeKind::Arrow { .. } => Kind::Arrow,
        ShapeKind::Freehand { .. } | ShapeKind::FreehandArrow { .. } | ShapeKind::Highlighter { .. } => Kind::Path,
        ShapeKind::Text { .. } => Kind::Text,
        ShapeKind::SpeechBalloon { .. } => Kind::Balloon,
        ShapeKind::Step { .. } => Kind::Step,
        ShapeKind::Blur | ShapeKind::Pixelate | ShapeKind::Magnify | ShapeKind::Spotlight => Kind::Effect,
        ShapeKind::Highlight => Kind::Marker,
        ShapeKind::Cursor => Kind::Cursor,
        ShapeKind::Image { .. } | ShapeKind::Clone { .. } => Kind::Image,
        ShapeKind::Emoji { .. } => Kind::Emoji,
        ShapeKind::SmartEraser => Kind::Plain,
    }
}

/// What a color swatch click changes.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum ColorTarget {
    /// Outline / line / text color.
    Main,
    /// Fill / text background.
    Fill,
    /// Text outline.
    Outline,
}

/// Whole-image operations. Rotations, flips and color effects keep the annotations
/// editable; framing effects (border, shadow, presets, auto crop) flatten them.
#[derive(Clone, Copy, Debug, PartialEq)]
enum ImageOp {
    RotateLeft,
    RotateRight,
    Rotate180,
    FlipH,
    FlipV,
    AutoCrop,
    Border,
    RoundedCorners,
    Shadow,
    Showcase,
    Grayscale,
    Invert,
    Sharpen,
    /// A window title bar around the image.
    Frame(captare_core::effects::FrameStyle),
    InnerShadow,
    /// The effect browser (catalogue, settings, live preview) on the flattened image.
    EffectsWindow,
    /// Flatten all annotations onto the base image (undoable).
    Flatten,
    ClearCrop,
    /// Apply the effect preset at this index of the app's effect presets.
    Preset(usize),
    /// Apply the inline Background Settings sidebar.
    BgShowcase { pad: u32, radius: u32, shadow: f32, from: CRgba, to: CRgba },
}

#[derive(Clone)]
pub enum EditorMode {
    /// Part of a capture pipeline: "Done" returns the image to the pipeline.
    Pipeline,
    /// Standalone editor on a file: "Save" writes back to it.
    File(PathBuf),
    /// A new image without a file yet: "Save" asks where to save it.
    Untitled,
}

enum Drag {
    Draw { shape: Shape, last: IPoint },
    Move { last: IPoint, moved: bool },
    /// `from` is the shape as it was when the drag began; `grab` is where the pointer
    /// went down and `at` where the handle was then, so the handle keeps its distance
    /// from the pointer. `moved`: the pointer has moved (an undo step was taken).
    Handle { index: usize, handle: Handle, from: Box<Shape>, grab: IPoint, at: IPoint, moved: bool },
    Pan { last: gpui::Point<Pixels> },
    Marquee { start: IPoint, end: IPoint, additive: bool },
    Crop { start: IPoint, end: IPoint },
    /// The box of a crop not applied yet, moved (`edges` 0, 0) or by its edges: -1 the
    /// left or top one, 1 the right or bottom one.
    CropBox { from: (IPoint, IPoint), edges: (i8, i8), grab: IPoint },
    CutOut { start: IPoint, end: IPoint },
    Clone { start: IPoint, end: IPoint },
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Dialog {
    ImageSize,
    CanvasSize,
    NewImage,
    Recent,
    Shortcuts,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Menu {
    Edit,
    Image,
    Options,
    Color,
    Font,
    Shadow,
    /// Emoji picker; the emoji is placed at this point.
    Emoji(IPoint),
    Dialog(Dialog),
}

pub struct Editor {
    doc: Document,
    /// Full document snapshots (cheap: the base image is shared), so whole-image
    /// operations like rotate or resize are undoable too.
    history: Vec<Document>,
    future: Vec<Document>,
    /// The redo steps a move or reshape set aside with its undo step: put back if the
    /// drag is cancelled.
    drag_future: Option<Vec<Document>>,
    /// Tag, time and selected shape ids of the last coalescable undo step.
    undo_tag: Option<(&'static str, std::time::Instant, Vec<u64>)>,
    prefs: Prefs,
    color_target: ColorTarget,
    menu: Option<Menu>,
    tool: Tool,
    /// The tool in use before the Eyedropper: the picked color is for it.
    tool_before_pick: Tool,
    /// Selected shape indices; the last one is the primary (its options are shown).
    sel: Vec<usize>,
    rendered: Option<Arc<RenderImage>>,
    /// The image without the shape whose text is being edited, shown instead of
    /// `rendered` meanwhile so the text isn't seen twice.
    text_under: Option<Arc<RenderImage>>,
    /// Tells a finished `text_under` render whether it is still wanted.
    text_under_token: u64,
    rendered_size: (u32, u32),
    render_generation: u64,
    /// Replaced textures, released from the GPU atlas on the next frame.
    stale: Vec<Arc<RenderImage>>,
    live: Option<live::Live>,
    /// Logical px per image px; 0 until first set: actual size (one image px per device
    /// px), which depends on the window's scale.
    zoom: f32,
    /// Effective zoom of the last frame (for work done outside `render`).
    last_zoom: f32,
    fit: bool,
    pan: (f32, f32),
    drag: Option<Drag>,
    /// The crop drawn and not applied yet: its top left and bottom right.
    crop_box: Option<(IPoint, IPoint)>,
    /// Where the picture shown belongs in the grown canvas (left, top, width, height),
    /// until the grown one is rendered.
    shown_at: Option<[f32; 4]>,
    /// The tool that gets the next key pressed as its shortcut.
    key_for: Option<Tool>,
    text_edit: Option<(Option<usize>, IPoint, Entity<EditableTextState>)>,
    done: Option<oneshot::Sender<Edited>>,
    /// The picture as it was last copied, until it is saved.
    copied: Option<Document>,
    mode: EditorMode,
    focus: FocusHandle,
    canvas: Bounds<Pixels>,
    next_id: u64,
    /// Edits not yet saved, copied or handed back: closing asks first (ShareX's
    /// "unsaved changes" prompt).
    dirty: bool,
    /// Bumped on every document change, so a whole-image operation running in the
    /// background can tell the image changed under it.
    revision: u64,
    /// Sequence number for saves, so an older background save never overwrites a newer one.
    save_gen: std::sync::Arc<std::sync::atomic::AtomicU64>,
    /// A whole-image operation (rotate, flip, effect) is running in the background.
    op_busy: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// The "discard changes?" prompt is open.
    asking_discard: bool,
    /// Pointer position in image coordinates (status bar).
    hover: Option<IPoint>,
    /// Recent frame times for the FPS readout.
    frames: std::collections::VecDeque<std::time::Instant>,
    /// Installed font families, loaded when the font menu first opens.
    fonts: Option<Arc<Vec<String>>>,
    dialog_keep_ratio: bool,
    dialog_color: CRgba,
    /// What the Recent Images dialog lists.
    recent: Vec<PathBuf>,
    /// Toggleable chrome (`Ctrl+H`) for distraction-free viewing/editing.
    show_toolbars: bool,
    /// Inline Background Settings sidebar (ShareX ImageEditor parity).
    show_bg_panel: bool,
    bg_pad: u32,
    bg_radius: u32,
    bg_shadow: f32,
    bg_preset: usize,
}

/// Distance of a selected shape's rotation handle above its top edge, screen px.
const ROTATE_GAP: f32 = 26.0;

const PALETTE: &[u32] = &[0xef4444, 0xf97316, 0xeab308, 0x22c55e, 0x06b6d4, 0x3b82f6, 0x8b5cf6, 0xec4899, 0xffffff, 0x9ca3af, 0x374151, 0x000000];

fn c(v: u32, a: u8) -> CRgba {
    CRgba([(v >> 16) as u8, (v >> 8) as u8, v as u8, a])
}

impl Editor {
    fn new(base: RgbaImage, mode: EditorMode, done: Option<oneshot::Sender<Edited>>, cx: &mut Context<Self>) -> Self {
        let prefs = Prefs::load();
        let tool = prefs.tool.as_deref().and_then(Tool::by_key).unwrap_or(Tool::Rectangle);
        let mut e = Editor {
            doc: Document::new(base),
            history: Vec::new(),
            future: Vec::new(),
            drag_future: None,
            undo_tag: None,
            color_target: ColorTarget::Main,
            menu: None,
            tool,
            tool_before_pick: Tool::Select,
            sel: Vec::new(),
            rendered: None,
            text_under: None,
            text_under_token: 0,
            rendered_size: (0, 0),
            render_generation: 0,
            stale: Vec::new(),
            live: None,
            zoom: 0.0,
            last_zoom: 0.0,
            fit: prefs.zoom_to_fit,
            pan: (0.0, 0.0),
            drag: None,
            crop_box: None,
            shown_at: None,
            key_for: None,
            text_edit: None,
            done,
            copied: None,
            mode,
            focus: cx.focus_handle(),
            canvas: Bounds::default(),
            next_id: 1,
            dirty: false,
            revision: 0,
            save_gen: std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0)),
            op_busy: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
            asking_discard: false,
            hover: None,
            frames: Default::default(),
            fonts: None,
            dialog_keep_ratio: true,
            dialog_color: CRgba::TRANSPARENT,
            recent: Vec::new(),
            show_toolbars: true,
            show_bg_panel: false,
            bg_pad: 48,
            bg_radius: 12,
            bg_shadow: 24.0,
            bg_preset: 0,
            prefs,
        };
        e.rerender(cx);
        // Debug builds only: preselect a tool or open a menu for visual checks.
        #[cfg(debug_assertions)]
        if let Some(v) = crate::debug_hooks::value(crate::debug_hooks::EDITOR) {
            e.debug_setup(&v, cx);
        }
        e
    }

    /// `CAPTARE_TEST_EDITOR`: a tool key, a menu name, or `sample` (sample shapes,
    /// some selected), optionally combined as `sample,edit-menu`.
    #[cfg(debug_assertions)]
    fn debug_setup(&mut self, v: &str, cx: &mut Context<Self>) {
        for part in v.split(',') {
            match part {
                "image-menu" => self.menu = Some(Menu::Image),
                "edit-menu" => self.menu = Some(Menu::Edit),
                "options-menu" => self.menu = Some(Menu::Options),
                "color-menu" => self.menu = Some(Menu::Color),
                "font-menu" => {
                    self.load_fonts(cx);
                    self.menu = Some(Menu::Font);
                }
                "emoji-menu" => self.menu = Some(Menu::Emoji(IPoint { x: 60.0, y: 60.0 })),
                "shadow-menu" => self.menu = Some(Menu::Shadow),
                "image-size" => self.open_dialog(Dialog::ImageSize),
                "canvas-size" => self.open_dialog(Dialog::CanvasSize),
                "new-image" => self.open_dialog(Dialog::NewImage),
                "recent" => self.open_dialog(Dialog::Recent),
                "shortcuts" => self.open_dialog(Dialog::Shortcuts),
                "grid" => self.prefs.show_grid = true,
                "sample" => self.debug_sample(cx),
                key => {
                    if let Some(t) = Tool::by_key(key) {
                        self.tool = t;
                    }
                }
            }
        }
    }

    #[cfg(debug_assertions)]
    fn debug_sample(&mut self, cx: &mut Context<Self>) {
        let (w, h) = (self.doc.base.width() as f32, self.doc.base.height() as f32);
        let p = |fx: f32, fy: f32| IPoint::new(w * fx, h * fy);
        let add = |e: &mut Editor, kind: ShapeKind, a: IPoint, b: IPoint| {
            let mut s = e.new_shape(kind, a);
            s.end = b;
            e.doc.shapes.push(s);
        };
        add(self, ShapeKind::Rectangle, p(0.08, 0.1), p(0.35, 0.4));
        let mut arrow = self.new_shape(ShapeKind::Arrow { head: ArrowHead::End, curved: false }, p(0.4, 0.75));
        arrow.end = p(0.7, 0.45);
        arrow.bend = Some(IPoint::new(0.5, 0.18));
        self.doc.shapes.push(arrow);
        add(self, ShapeKind::Text { text: "Outlined Text".into(), background: false, outline: true }, p(0.1, 0.55), p(0.1, 0.55));
        add(self, ShapeKind::Text { text: "Text Background".into(), background: true, outline: false }, p(0.1, 0.75), p(0.1, 0.75));
        let mut step = self.new_shape(ShapeKind::Step { number: 1 }, p(0.8, 0.2));
        step.end = step.start;
        step.tail = Some(IPoint::new(-1.6, 1.8));
        self.doc.shapes.push(step);
        add(self, ShapeKind::Pixelate, p(0.75, 0.6), p(0.95, 0.9));
        self.doc.renumber_steps(self.prefs.step_start);
        self.sel = vec![0, 1];
        self.tool = Tool::Select;
        self.commit(cx);
    }

    /// The selected shape whose options are shown (the last selected).
    fn primary(&self) -> Option<usize> {
        self.sel.last().copied().filter(|i| *i < self.doc.shapes.len())
    }

    /// Style group currently being edited: the primary shape's, else the tool's.
    fn group(&self) -> Group {
        match self.primary().and_then(|i| self.doc.shapes.get(i)) {
            Some(s) => Group::of_shape(&s.kind),
            None => Group::of_tool(self.tool),
        }
    }

    fn style(&self) -> &Style {
        &self.prefs.styles[self.group().index()]
    }

    /// Offset (image px) of the rendered output's top-left within base coordinates.
    fn view_origin(&self) -> (f32, f32) {
        let pad = self.doc.canvas_padding as f32;
        match self.doc.crop {
            Some(r) => (r.x as f32 - pad, r.y as f32 - pad),
            None => (-pad, -pad),
        }
    }

    fn view_size(&self) -> (f32, f32) {
        let (w, h) = self.doc.output_size();
        (w as f32, h as f32)
    }

    fn effective_zoom(&self, window_scale: f32) -> f32 {
        if self.fit {
            let (vw, vh) = self.view_size();
            let cw: f32 = f32::from(self.canvas.size.width) - 48.0;
            let ch: f32 = f32::from(self.canvas.size.height) - 48.0;
            if cw <= 0.0 || ch <= 0.0 || vw <= 0.0 || vh <= 0.0 {
                return 1.0 / window_scale;
            }
            (cw / vw).min(ch / vh).min(1.0 / window_scale)
        } else if self.zoom > 0.0 {
            self.zoom
        } else {
            1.0 / window_scale
        }
    }

    /// Screen rectangle of the rendered image.
    fn image_rect(&self, zoom: f32) -> Bounds<Pixels> {
        let (vw, vh) = self.view_size();
        let w = vw * zoom;
        let h = vh * zoom;
        let cx0 = f32::from(self.canvas.origin.x) + (f32::from(self.canvas.size.width) - w) / 2.0 + self.pan.0;
        let cy0 = f32::from(self.canvas.origin.y) + (f32::from(self.canvas.size.height) - h) / 2.0 + self.pan.1;
        // Whole device pixels keep the 100% view crisp.
        Bounds::new(point(px(cx0.round()), px(cy0.round())), size(px(w), px(h)))
    }

    fn to_image(&self, p: gpui::Point<Pixels>, zoom: f32) -> IPoint {
        let r = self.image_rect(zoom);
        let (ox, oy) = self.view_origin();
        IPoint { x: (f32::from(p.x) - f32::from(r.origin.x)) / zoom + ox, y: (f32::from(p.y) - f32::from(r.origin.y)) / zoom + oy }
    }

    fn to_screen(&self, p: IPoint, zoom: f32) -> gpui::Point<Pixels> {
        let r = self.image_rect(zoom);
        let (ox, oy) = self.view_origin();
        point(px(f32::from(r.origin.x) + (p.x - ox) * zoom), px(f32::from(r.origin.y) + (p.y - oy) * zoom))
    }

    /// Snap an image point to the grid when snapping is on.
    fn snap(&self, p: IPoint) -> IPoint {
        if !self.prefs.snap_to_grid {
            return p;
        }
        let g = self.prefs.grid_size.max(2) as f32;
        let (ox, oy) = self.view_origin();
        IPoint::new(((p.x - ox) / g).round() * g + ox, ((p.y - oy) / g).round() * g + oy)
    }

    fn load_fonts(&mut self, cx: &mut Context<Self>) {
        if self.fonts.is_some() {
            return;
        }
        self.fonts = Some(Arc::new(Vec::new()));
        cx.spawn(async move |this, cx| {
            let list = cx.background_spawn(async { captare_image::text::font_families() }).await;
            let _ = this.update(cx, |e, cx| {
                e.fonts = Some(Arc::new(list));
                cx.notify();
            });
        })
        .detach();
    }

    /// Persist options (and tool styles when "Remember Tool Options" is on).
    fn save_prefs(&mut self) {
        self.prefs.tool = Some(self.tool.key().to_string());
        self.prefs.save();
    }
}

/// Whether enough of a window shows on one of the displays to use it (the one it was on may
/// be gone). Unknown displays count as fine.
fn on_a_display(w: Bounds<Pixels>, displays: &[Bounds<Pixels>]) -> bool {
    displays.is_empty()
        || displays.iter().any(|d| {
            let seen = w.intersect(d).size;
            seen.width >= px(100.0) && seen.height >= px(50.0)
        })
}

fn window_options(img_w: u32, img_h: u32, prefs: &Prefs, cx: &App) -> WindowOptions {
    let db = crate::ui::window::primary_area(cx);
    let (dw, dh) = db.map(|b| (f32::from(b.size.width), f32::from(b.size.height))).unwrap_or((1600.0, 1000.0));
    let (w, h) = match prefs.start_mode {
        // (Not `clamp`: on a small or strongly scaled screen the least size is the larger one.)
        StartMode::AutoSize => ((img_w as f32 + 120.0).max(960.0).min(dw * 0.9), (img_h as f32 + 200.0).max(660.0).min(dh * 0.9)),
        _ => ((dw * 0.7).max(960.0).min(dw), (dh * 0.75).max(660.0).min(dh)),
    };
    let mut bounds = match db {
        Some(b) => Bounds::centered_at(b.center(), size(px(w), px(h))),
        None => Bounds::new(point(px(80.0), px(80.0)), size(px(w), px(h))),
    };
    if prefs.start_mode == StartMode::PreviousState
        && let Some((x, y, w, h)) = prefs.last_bounds
        && w >= 320.0
        && h >= 240.0
    {
        let last = Bounds::new(point(px(x), px(y)), size(px(w), px(h)));
        let displays: Vec<_> = cx.displays().iter().map(|d| d.bounds()).collect();
        if on_a_display(last, &displays) {
            bounds = last;
        }
    }
    let mut opts = crate::ui::window::app_window_options(crate::ui::window::title(tr("Editor")), bounds, (700.0, 420.0));
    opts.window_bounds = Some(match prefs.start_mode {
        StartMode::Maximized => gpui::WindowBounds::Maximized(bounds),
        StartMode::Fullscreen => gpui::WindowBounds::Fullscreen(bounds),
        StartMode::PreviousState if prefs.last_maximized => gpui::WindowBounds::Maximized(bounds),
        _ => gpui::WindowBounds::Windowed(bounds),
    });
    opts
}

/// How an editor was closed.
pub enum Edited {
    /// Continue with this image.
    Done(RgbaImage),
    /// Closed without continuing, after this was copied: a capture is still saved then, when
    /// saving is on (see [`crate::pipeline::save_copied`]).
    Copied(Box<Document>),
    Cancelled,
}

/// Open the editor. The receiver resolves when it is closed.
pub fn open(image: RgbaImage, mode: EditorMode, cx: &mut App) -> oneshot::Receiver<Edited> {
    let (tx, rx) = oneshot::channel();
    let what = match &mode {
        EditorMode::File(p) => p.display().to_string(),
        EditorMode::Pipeline => "a capture".into(),
        EditorMode::Untitled => "a new image".into(),
    };
    if let EditorMode::File(p) = &mode {
        recent::add(p.clone(), cx);
    }
    log::info!("{}editor opens {what} ({}×{})", crate::trail::current(), image.width(), image.height());
    let prefs = Prefs::load();
    crate::ui::placement::follow(&crate::ui::window::title(tr("Editor")), prefs.start_mode == StartMode::PreviousState);
    let opts = window_options(image.width(), image.height(), &prefs, cx);
    let res = crate::ui::window::open_bare_unremembered(cx, opts, move |window, cx| {
        crate::ui::window::trace_first_frame("Editor", window);
        let view = cx.new(|cx| Editor::new(image, mode, Some(tx), cx));
        let fh = view.read(cx).focus.clone();
        fh.focus(window, cx);
        let v2 = view.clone();
        crate::ui::csd::has_edits(window, move |cx| {
            let e = v2.read(cx);
            // Text still being typed is an edit too.
            e.dirty || e.text_edit.as_ref().is_some_and(|(i, _, s)| i.is_some() || !s.read(cx).as_str().trim().is_empty())
        });
        // Closing the window without "Done" cancels.
        let v2 = view.clone();
        crate::ui::csd::on_close(window, cx, move |window, cx| {
            // Text still being typed is an edit too.
            v2.update(cx, |e, cx| e.finish_text(cx));
            if v2.read(cx).dirty {
                ask_discard(&v2, window, cx);
                return false;
            }
            v2.update(cx, |e, _| {
                e.remember_bounds(window);
                e.save_prefs();
                if let Some(tx) = e.done.take() {
                    let _ = tx.send(e.copied.take().map_or(Edited::Cancelled, |d| Edited::Copied(Box::new(d))));
                }
            });
            true
        });
        view
    });
    if let Err(e) = res {
        log::error!("cannot open editor: {e:#}");
    }
    rx
}

/// Unsaved edits and the window is closing: ask first; "Discard" closes it.
fn ask_discard(view: &Entity<Editor>, window: &mut Window, cx: &mut App) {
    if view.read(cx).asking_discard {
        return;
    }
    view.update(cx, |e, _| e.asking_discard = true);
    let answer = window.prompt(
        gpui::PromptLevel::Warning,
        tr("Discard your changes?"),
        Some(tr("The edits to this image have not been saved, copied or uploaded.")),
        &[tr("Discard"), tr("Cancel")],
        cx,
    );
    let view = view.clone();
    let handle = window.window_handle();
    cx.spawn(async move |cx| {
        let answer = answer.await.ok();
        log::debug!("editor: unsaved edits are {}", if answer == Some(0) { "discarded" } else { "kept" });
        cx.update(|cx| {
            view.update(cx, |e, _| {
                e.asking_discard = false;
                if answer == Some(0) {
                    e.dirty = false;
                }
            });
            if answer == Some(0) {
                let _ = handle.update(cx, |_, window, cx| crate::ui::csd::request_close(window, cx));
            }
        });
    })
    .detach();
}

pub fn open_file(path: PathBuf, cx: &mut App) {
    let p = path.clone();
    cx.spawn(async move |cx| {
        let img = cx.background_spawn(async move { captare_image::encode::open(&p) }).await;
        cx.update(|cx| match img {
            Ok(img) => {
                drop(open(img, EditorMode::File(path), cx));
            }
            Err(e) => crate::pipeline::error(tr("Cannot open image"), &e, cx),
        });
    })
    .detach();
}

/// Open an image as an untitled copy so Save / Done prompts Save As instead of overwriting
/// a backup or saving into Captare's temporary scratch cache.
pub fn open_copy(path: PathBuf, cx: &mut App) {
    cx.spawn(async move |cx| {
        let img = cx.background_spawn(async move { captare_image::encode::open(&path) }).await;
        cx.update(|cx| match img {
            Ok(img) => {
                drop(open(img, EditorMode::Untitled, cx));
            }
            Err(e) => crate::pipeline::error(tr("Cannot open image"), &e, cx),
        });
    })
    .detach();
}

fn cursor_label(c: CursorType) -> &'static str {
    match c {
        CursorType::Arrow => tr("Arrow"),
        CursorType::Hand => tr("Hand"),
        CursorType::IBeam => tr("Text"),
        CursorType::Cross => tr("Cross"),
        CursorType::Wait => tr("Wait"),
        CursorType::AppStarting => tr("Busy"),
        CursorType::Help => tr("Help"),
        CursorType::No => tr("Not Allowed"),
        CursorType::SizeAll => tr("Move"),
        CursorType::SizeNS => tr("Resize ↕"),
        CursorType::SizeWE => tr("Resize ↔"),
        CursorType::SizeNWSE => tr("Resize ⤡"),
        CursorType::SizeNESW => tr("Resize ⤢"),
        CursorType::UpArrow => tr("Up Arrow"),
    }
}

#[cfg(test)]
mod key_tests {
    use super::*;

    #[test]
    fn a_window_on_a_removed_display_is_not_restored() {
        let b = |x: f32, y: f32, w: f32, h: f32| Bounds::new(point(px(x), px(y)), size(px(w), px(h)));
        let (first, second) = (b(0.0, 0.0, 1920.0, 1080.0), b(1920.0, 0.0, 1920.0, 1080.0));
        let window = b(2000.0, 100.0, 900.0, 700.0);
        assert!(on_a_display(window, &[first, second]));
        assert!(!on_a_display(window, &[first]));
        assert!(!on_a_display(b(1915.0, 0.0, 900.0, 700.0), &[first]), "a sliver is not enough");
        assert!(on_a_display(b(-200.0, 300.0, 900.0, 700.0), &[first]));
        assert!(on_a_display(window, &[]));
    }

    #[test]
    fn tool_keys_are_unique_and_sharex() {
        let mut seen = std::collections::HashSet::new();
        for (t, _, tip, k) in Tool::ALL.iter().flatten() {
            assert!(seen.insert(*k), "duplicate editor key {k} ({t:?})");
            assert!(tip.ends_with(&format!("({})", k.to_uppercase())), "{tip}");
            assert_eq!(Tool::by_key(k), Some(*t));
        }
        // ShareX's image editor keys.
        for (k, t) in [
            ("m", Tool::Select),
            ("r", Tool::Rectangle),
            ("e", Tool::Ellipse),
            ("f", Tool::Freehand),
            ("l", Tool::Line),
            ("a", Tool::Arrow),
            ("o", Tool::TextOutline),
            ("t", Tool::TextBackground),
            ("s", Tool::Balloon),
            ("i", Tool::Step),
            ("b", Tool::Blur),
            ("p", Tool::Pixelate),
            ("h", Tool::Marker),
            ("c", Tool::Crop),
            ("x", Tool::CutOut),
        ] {
            assert_eq!(Tool::by_key(k), Some(t), "{k}");
        }
    }
}
