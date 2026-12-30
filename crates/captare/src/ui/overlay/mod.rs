//! Full-screen capture overlay: region selection, window picking, color picking, ruler,
//! OCR/QR region and recording-region selection.
//!
//! One overlay surface is opened per monitor (a `wlr-layer-shell` overlay surface on
//! Wayland, a borderless pop-up elsewhere). They all share one [`Session`] entity which
//! holds the selection in *global logical* coordinates, so a drag can start on one
//! monitor and end on another even when they have different scale factors. Each
//! surface draws its monitor's frozen screenshot at native resolution, so the overlay
//! is pixel-exact on HiDPI and fractional-scale outputs.
//!
//! Region and freehand captures also get ShareX's in-capture annotation toolbar: shapes
//! (kept in global logical coordinates in the session) are drawn onto the frozen
//! screenshot before confirming. The shape being dragged is previewed with gpui
//! primitives; committed shapes are rendered with the annotation engine on the
//! background executor into a per-monitor composite that replaces the screenshot.

use std::sync::{Arc, Mutex};

use captare_capture::{MonitorShot, WindowInfo};
use captare_core::config::RegionSettings;
use captare_core::effects::Rgba as CRgba;
use captare_core::{Layout, Monitor, Rect};
use captare_image::annotate::{ArrowHead, Document, Handle as AHandle, Point as IPoint, Shape, ShapeKind, Style};
use futures::channel::oneshot;
use gpui::Focusable as _;
use gpui::{
    AnyWindowHandle, App, Bounds, Context, CursorStyle, Entity, FocusHandle, KeyDownEvent, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, PathBuilder, Pixels, Point,
    RenderImage, Rgba, ScrollWheelEvent, Window, WindowBounds, WindowKind, WindowOptions, canvas, div, point, prelude::*, px, size,
};
use gpui_ce_elements::editable_text::{EditableTextState, StringStorage, text_area};
use image::RgbaImage;

use crate::i18n::{n_, tr};
use crate::theme::{Theme, from_core, with_alpha};
use crate::ui::widgets::fill;
use crate::ui::widgets::{color_swatch, icon, icon_button, tool_button};

mod annotate;
mod live;
pub(crate) mod paint;
mod session;
mod shapes;
mod toolbar;
mod view;

use paint::*;
pub use shapes::render_annotations;
use shapes::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OverlayMode {
    Region,
    Freehand,
    /// Like Region, with the ellipse inside the area as the shape.
    Ellipse,
    Window,
    ColorPicker,
    Ruler,
    /// Region for OCR / QR / recording / pin - same UI as Region but no toolbar.
    Select,
    /// Region over the *live* desktop: transparent surfaces that only draw the dim,
    /// border, handles and size label (no frozen screenshot, magnifier, crosshair or
    /// toolbar). The caller captures the screen after the overlay has closed.
    Transparent,
}

/// What the user chose in the quick toolbar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuickAction {
    /// Run the configured after-capture tasks.
    Default,
    Copy,
    Save,
    Upload,
    Edit,
    Pin,
    Ocr,
    Qr,
}

/// A rectangle to capture and, for a shape inside it, the outline it is cut to (global
/// logical coordinates).
pub type Area = (Rect, Option<Vec<(f32, f32)>>);

pub struct OverlayResult {
    pub region: Rect,
    pub polygon: Option<Vec<(f32, f32)>>,
    pub window: Option<WindowInfo>,
    pub action: QuickAction,
    pub color: Option<[u8; 4]>,
    pub shots: Arc<Vec<MonitorShot>>,
    /// Additional areas for multi-region capture.
    pub extra_regions: Vec<Area>,
    /// Annotations drawn in the overlay, in global logical coordinates. Render them onto
    /// a stitched region with [`render_annotations`].
    pub annotations: Vec<Shape>,
    /// The mouse cursor is to be in the capture (the toggle beside Annotate).
    pub cursor_on: bool,
}

/// The mouse cursor of an overlay's frozen screen: a layer of its own (grabbed without the
/// cursor), and whether it shows at first.
#[derive(Default)]
pub struct OverlayCursor {
    pub layer: Option<captare_capture::CursorLayer>,
    pub on: bool,
}

// ---------------------------------------------------------------------------------------
// Annotation tools

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ATool {
    Region,
    Select,
    Rectangle,
    Ellipse,
    Line,
    Arrow,
    Freehand,
    Text,
    Balloon,
    Step,
    ImageFile,
    ImageScreen,
    Emoji,
    Highlight,
    Eraser,
    Blur,
    Pixelate,
    Magnify,
    Spotlight,
}

/// Which option groups the strip under the toolbar shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
struct Opts {
    color: bool,
    width: bool,
    font: bool,
    strength: bool,
}

impl ATool {
    /// (tool, icon, tooltip (English; shown through `tr`), shortcut key), in ShareX order.
    const ALL: &'static [(ATool, &'static str, &'static str, &'static str)] = &[
        (ATool::Region, "region", n_("Region (C)"), "c"),
        (ATool::Select, "select", n_("Select & Move (V)"), "v"),
        (ATool::Rectangle, "rect", n_("Rectangle (R)"), "r"),
        (ATool::Ellipse, "ellipse", n_("Ellipse (E)"), "e"),
        (ATool::Line, "line", n_("Line (L)"), "l"),
        (ATool::Arrow, "arrow", n_("Arrow (A)"), "a"),
        (ATool::Freehand, "pen", n_("Freehand (P)"), "p"),
        (ATool::Text, "text", n_("Text (T)"), "t"),
        (ATool::Balloon, "balloon", n_("Speech Balloon (B)"), "b"),
        (ATool::Step, "step", n_("Step Number (N)"), "n"),
        (ATool::ImageFile, "image", n_("Insert Image from File (I)"), "i"),
        (ATool::ImageScreen, "screen-image", n_("Insert Image from Screen (J)"), "j"),
        (ATool::Emoji, "emoji", n_("Emoji (Y)"), "y"),
        (ATool::Highlight, "marker", n_("Highlight (H)"), "h"),
        (ATool::Eraser, "eraser", n_("Smart Eraser (Z)"), "z"),
        (ATool::Blur, "blur", n_("Blur (U)"), "u"),
        (ATool::Pixelate, "pixelate", n_("Pixelate (X)"), "x"),
        (ATool::Magnify, "magnify", n_("Magnify (G)"), "g"),
        (ATool::Spotlight, "spotlight", n_("Spotlight (S)"), "s"),
    ];

    fn by_key(key: &str) -> Option<ATool> {
        ATool::ALL.iter().find(|(.., k)| *k == key).map(|(t, ..)| *t)
    }

    /// Shape kind for tools that are drawn by dragging.
    fn drag_kind(self) -> Option<ShapeKind> {
        Some(match self {
            ATool::Rectangle => ShapeKind::Rectangle,
            ATool::Ellipse => ShapeKind::Ellipse,
            ATool::Line => ShapeKind::Line,
            ATool::Arrow => ShapeKind::Arrow { head: ArrowHead::End },
            ATool::Freehand => ShapeKind::Freehand { points: vec![] },
            ATool::Highlight => ShapeKind::Highlight,
            ATool::Eraser => ShapeKind::SmartEraser,
            ATool::Blur => ShapeKind::Blur,
            ATool::Pixelate => ShapeKind::Pixelate,
            ATool::Magnify => ShapeKind::Magnify,
            ATool::Spotlight => ShapeKind::Spotlight,
            _ => return None,
        })
    }

    /// The tool that creates shapes of `kind` (for the options strip of a selection).
    fn of_kind(kind: &ShapeKind) -> ATool {
        match kind {
            ShapeKind::Rectangle => ATool::Rectangle,
            ShapeKind::Ellipse => ATool::Ellipse,
            ShapeKind::Line => ATool::Line,
            ShapeKind::Arrow { .. } => ATool::Arrow,
            ShapeKind::Freehand { .. } | ShapeKind::FreehandArrow { .. } | ShapeKind::Highlighter { .. } => ATool::Freehand,
            ShapeKind::Text { .. } => ATool::Text,
            ShapeKind::SpeechBalloon { .. } => ATool::Balloon,
            ShapeKind::Step { .. } => ATool::Step,
            ShapeKind::Emoji { .. } => ATool::Emoji,
            ShapeKind::Highlight => ATool::Highlight,
            ShapeKind::SmartEraser => ATool::Eraser,
            ShapeKind::Blur => ATool::Blur,
            ShapeKind::Pixelate => ATool::Pixelate,
            ShapeKind::Magnify => ATool::Magnify,
            ShapeKind::Spotlight => ATool::Spotlight,
            _ => ATool::Select,
        }
    }

    fn opts(self) -> Opts {
        use ATool::*;
        Opts {
            color: matches!(self, Rectangle | Ellipse | Line | Arrow | Freehand | Text | Balloon | Step | Highlight | Magnify),
            width: matches!(self, Rectangle | Ellipse | Line | Arrow | Freehand | Balloon | Magnify),
            font: matches!(self, Text | Balloon | Step | Emoji),
            strength: matches!(self, Blur | Pixelate),
        }
    }
}

/// Fade-in of the dimming when the overlay appears.
const OPEN_FADE_MS: u64 = 160;
/// Fade-out (with flash) after a capture, and after cancelling.
/// (`pipeline::OVERLAY_SETTLE` waits this long, then some: keep the two in step.)
const CAPTURE_FADE_MS: u64 = 170;
const CANCEL_FADE_MS: u64 = 110;
/// Speed of the marching-ants border, in pixels per second.
const ANTS_SPEED: f32 = 28.0;

const SWATCHES: [u32; 8] = [0xef4444, 0xf97316, 0xeab308, 0x22c55e, 0x3b82f6, 0x8b5cf6, 0xffffff, 0x000000];
const WIDTHS: [f32; 3] = [2.0, 4.0, 7.0];
const FONT_SIZES: [f32; 3] = [16.0, 24.0, 36.0];
const STRENGTHS: [f32; 3] = [6.0, 12.0, 24.0];
fn crgba(v: u32, a: u8) -> CRgba {
    CRgba([(v >> 16) as u8, (v >> 8) as u8, v as u8, a])
}

enum ADrag {
    Draw(Shape),
    Move {
        index: usize,
        last: IPoint,
        moved: bool,
    },
    Handle {
        index: usize,
        handle: AHandle,
        /// The shape as it was when the drag began.
        from: Box<Shape>,
        /// The undo step is taken at the first real change, so a click adds none.
        changed: bool,
        /// The rotation handle is under the shape ([`annotate::rotation_handle`]).
        below: bool,
        /// Where the handle is from the pointer that grabbed it: it keeps that distance
        /// instead of jumping onto the pointer.
        grab: (f32, f32),
    },
    /// "Insert image from screen": choosing the source area.
    Clone {
        start: (f32, f32),
        end: (f32, f32),
    },
}

struct TextEdit {
    /// Shape being edited, `None` for a new one.
    index: Option<usize>,
    at: (f32, f32),
    balloon: bool,
    state: Entity<EditableTextState>,
}

/// Per-monitor display state: the frozen screenshot and its annotated composite.
struct Layer {
    original: Arc<RenderImage>,
    composite: Option<Arc<RenderImage>>,
    /// Images replaced since the last frame, to be dropped from the GPU atlas.
    stale: Vec<Arc<RenderImage>>,
    /// Kept between renders so the base-image cache survives.
    doc: Option<Arc<Mutex<Document>>>,
    /// Shapes (physical monitor space) the composite should show.
    wanted: Vec<Shape>,
    generation: u64,
    busy: bool,
    /// The generation `composite` shows, and its pixels (what live patches draw over).
    rendered: u64,
    under: Option<Arc<captare_image::annotate::Pixmap>>,
    /// The shape being edited, drawn exactly: physical-pixel rect and image.
    patch: Option<(Rect, Arc<RenderImage>)>,
    patch_busy: bool,
    patch_dirty: bool,
    /// After the drag: drop the patch once the composite of this generation is shown.
    drop_patch_at: Option<u64>,
}

// ---------------------------------------------------------------------------------------
// Region selection

#[derive(Clone, Copy, Debug, PartialEq)]
enum Handle {
    N,
    S,
    E,
    W,
    NE,
    NW,
    SE,
    SW,
}

#[derive(Clone, Copy, Debug)]
enum Drag {
    /// `held`: Ctrl has been down since the press (it adds a region), so it doesn't move the
    /// area until it was let go.
    New { anchor: (f32, f32), held: bool },
    Move { grab: (f32, f32), orig: RectF },
    Resize { handle: Handle, orig: RectF, grab: (f32, f32) },
    Freehand,
}

#[derive(Clone, Copy, Debug, PartialEq, Default)]
struct RectF {
    x: f32,
    y: f32,
    w: f32,
    h: f32,
}

impl RectF {
    fn from_points(a: (f32, f32), b: (f32, f32)) -> RectF {
        RectF { x: a.0.min(b.0), y: a.1.min(b.1), w: (a.0 - b.0).abs(), h: (a.1 - b.1).abs() }
    }
    fn to_rect(self) -> Rect {
        let x0 = self.x.round() as i32;
        let y0 = self.y.round() as i32;
        let x1 = (self.x + self.w).round() as i32;
        let y1 = (self.y + self.h).round() as i32;
        Rect::new(x0, y0, x1 - x0, y1 - y0)
    }
    fn from_rect(r: Rect) -> RectF {
        RectF { x: r.x as f32, y: r.y as f32, w: r.w as f32, h: r.h as f32 }
    }
    fn contains(&self, p: (f32, f32)) -> bool {
        p.0 >= self.x && p.1 >= self.y && p.0 <= self.x + self.w && p.1 <= self.y + self.h
    }
}

/// Shared state for every overlay surface of one capture.
pub struct Session {
    mode: OverlayMode,
    shots: Arc<Vec<MonitorShot>>,
    layout: Layout,
    windows: Vec<WindowInfo>,
    settings: RegionSettings,
    cursor: (f32, f32),
    drag: Option<Drag>,
    selection: Option<RectF>,
    extra: Vec<RectF>,
    freehand: Vec<(f32, f32)>,
    hovered_window: Option<usize>,
    /// The windows whose parts were looked for.
    looked_into: std::collections::HashSet<String>,
    /// The area is taken whole, whatever the shape (a mouse button chose it).
    whole: bool,
    /// For the mouse button that captures it.
    last_region: Option<Rect>,
    ruler: Option<((f32, f32), (f32, f32))>,
    /// Measure: how far the color under the mouse reaches, and whether a click holds it.
    edges: Option<Edges>,
    edges_held: bool,
    /// How different (0-255) a color may be before it counts as an edge.
    tolerance: u8,
    magnifier_zoom: u32,
    done: Option<oneshot::Sender<Option<OverlayResult>>>,
    handles: Vec<AnyWindowHandle>,
    /// Set while closing: surfaces render an arrow cursor for one frame before being
    /// destroyed, so the compositor never keeps our crosshair cursor afterwards.
    closing: bool,
    /// When closing started, and whether a capture was taken (plays the capture flash).
    closed_at: Option<(std::time::Instant, bool)>,

    // Annotation toolbar.
    /// The toolbar is available in this capture.
    annotate: bool,
    tool: ATool,
    shapes: Vec<Shape>,
    history: Vec<Vec<Shape>>,
    future: Vec<Vec<Shape>>,
    /// The redo steps a move or reshape set aside with its undo step: put back if the
    /// drag is cancelled.
    drag_future: Option<Vec<Vec<Shape>>>,
    selected_shape: Option<usize>,
    style: Style,
    highlight_color: CRgba,
    width_level: usize,
    font_level: usize,
    strength_level: usize,
    next_id: u64,
    adrag: Option<ADrag>,
    text_edit: Option<TextEdit>,
    emoji_at: Option<(f32, f32)>,
    /// Dragged toolbar position (global logical top-left); `None` = centered at the top
    /// of `toolbar_monitor`.
    toolbar_pos: Option<(f32, f32)>,
    toolbar_grab: Option<(f32, f32)>,
    /// The monitor the mouse is on (index into `shots`).
    toolbar_monitor: Option<usize>,
    /// The dragged toolbar's size (global logical).
    toolbar_size: (f32, f32),
    layers: Vec<Layer>,
    /// Surfaces are temporarily closed (a file dialog is open).
    suspended: bool,
    /// The cursor's own layer, when the screen was grabbed without it, and its picture.
    cursor_layer: Option<(captare_capture::CursorLayer, Arc<RenderImage>)>,
    /// The cursor is shown and goes into the capture.
    cursor_on: bool,
}

// ---------------------------------------------------------------------------------------
// Surfaces

/// One surface of the overlay, covering one monitor.
pub struct OverlayView {
    session: Entity<Session>,
    monitor: Monitor,
    /// Index of this monitor in the session's shots / layers.
    index: usize,
    focus: FocusHandle,
    /// Last measured bounds of the annotation toolbar (local).
    tb_bounds: Option<Bounds<Pixels>>,
    /// Its first frame was drawn.
    drawn: bool,
    /// Second frame (drives the fade-in and the marching-ants border).
    shown_at: Option<std::time::Instant>,
    /// A redraw timer is pending (one at a time, only while something animates).
    tick_pending: bool,
}

/// Snapshot of the toolbar state used while building its elements.
struct ToolbarState {
    tool: ATool,
    opts: Opts,
    color: CRgba,
    width_level: usize,
    font_level: usize,
    strength_level: usize,
    can_undo: bool,
    can_redo: bool,
    has_selected: bool,
}

/// [`Session::cursor`] until the desktop has said where the mouse is: on no monitor.
#[cfg(target_os = "linux")]
const POINTER_UNKNOWN: (f32, f32) = (-1.0e7, -1.0e7);

/// Open an overlay on every monitor. Resolves to `None` when cancelled.
pub fn open(mode: OverlayMode, shots: Arc<Vec<MonitorShot>>, windows: Vec<WindowInfo>, settings: RegionSettings, mouse: OverlayCursor, cx: &mut App) -> oneshot::Receiver<Option<OverlayResult>> {
    let (tx, rx) = oneshot::channel();
    let layout = Layout { monitors: shots.iter().map(|s| s.monitor.clone()).collect() };
    // Start at the real pointer, so the hovered window, magnifier and hints show on the
    // monitor the mouse is on before it first moves (ShareX does the same); the primary
    // monitor's centre where the desktop doesn't tell. On Linux it is asked for below, off the
    // UI thread (on KDE that runs a KWin script); until then none of them shows, or they would
    // appear in the centre and jump to the mouse.
    let centre = layout.primary().map(|m| (m.logical.x as f32 + m.logical.w as f32 / 2.0, m.logical.y as f32 + m.logical.h as f32 / 2.0)).unwrap_or_default();
    #[cfg(windows)]
    let cursor = captare_capture::cursor_logical().map(|(x, y)| (x as f32 + 0.5, y as f32 + 0.5)).unwrap_or(centre);
    #[cfg(target_os = "linux")]
    let cursor = POINTER_UNKNOWN;
    #[cfg(not(any(windows, target_os = "linux")))]
    let cursor = centre;
    let placeholder = image::RgbaImage::new(1, 1);
    let layers = shots
        .iter()
        .map(|shot| Layer {
            // Transparent mode has no screenshot: skip uploading the placeholder image.
            original: crate::images::to_render(if mode == OverlayMode::Transparent { &placeholder } else { &shot.image }),
            composite: None,
            stale: vec![],
            doc: None,
            wanted: vec![],
            generation: 0,
            busy: false,
            rendered: 0,
            under: None,
            patch: None,
            patch_busy: false,
            patch_dirty: false,
            drop_patch_at: None,
        })
        .collect();
    // Only Windows tells where the mouse is at once.
    let toolbar_monitor = if cfg!(windows) { shots.iter().position(|s| s.monitor.logical.contains(cursor.0 as i32, cursor.1 as i32)) } else { None };
    let annotate = settings.annotation_toolbar && matches!(mode, OverlayMode::Region | OverlayMode::Freehand | OverlayMode::Ellipse);
    let style = Style { stroke: crgba(0xef4444, 255), shadow: true, ..Default::default() };
    let cursor_layer = mouse.layer.map(|l| {
        let r = crate::images::to_render(&l.image);
        (l, r)
    });
    let session = cx.new(|cx| Session {
        cursor_layer,
        cursor_on: mouse.on,
        mode,
        shots: shots.clone(),
        layout,
        windows,
        magnifier_zoom: settings.magnifier_zoom.clamp(4, 40),
        settings,
        cursor,
        drag: None,
        selection: None,
        extra: vec![],
        freehand: vec![],
        hovered_window: None,
        looked_into: Default::default(),
        whole: false,
        last_region: crate::state::AppState::config(cx).capture.last_region_in(captare_capture::logical_unit()).map(Rect::from_array),
        ruler: None,
        edges: None,
        edges_held: false,
        tolerance: 8,
        done: Some(tx),
        handles: vec![],
        closing: false,
        closed_at: None,
        annotate,
        tool: ATool::Region,
        shapes: vec![],
        history: vec![],
        future: vec![],
        drag_future: None,
        selected_shape: None,
        style,
        highlight_color: crgba(0xffeb3b, 255),
        width_level: 1,
        font_level: 1,
        strength_level: 1,
        next_id: 1,
        adrag: None,
        text_edit: None,
        emoji_at: None,
        toolbar_pos: None,
        toolbar_grab: None,
        toolbar_monitor,
        toolbar_size: (0.0, 0.0),
        layers,
        suspended: false,
    });
    // The window under the starting point is highlighted (and taken by Enter) before the
    // mouse first moves.
    session.update(cx, |s, cx| s.refresh_hover(cx));
    #[cfg(target_os = "linux")]
    {
        let weak = session.downgrade();
        cx.spawn(async move |cx| {
            let at = cx.background_spawn(async { captare_capture::cursor_logical() }).await;
            let _ = weak.update(cx, |s, cx| {
                // Once the pointer has moved or a button is down, the overlay's own
                // events know better.
                if s.pointer_known() || s.closing || s.dragging() {
                    return;
                }
                match at.filter(|&(x, y)| s.layout.monitor_at(x, y).is_some()) {
                    Some((x, y)) => {
                        s.cursor = (x as f32 + 0.5, y as f32 + 0.5);
                        s.toolbar_monitor = s.shots.iter().position(|m| m.monitor.logical.contains(x, y));
                    }
                    None => s.cursor = centre,
                }
                s.refresh_hover(cx);
                cx.notify();
            });
        })
        .detach();
    }

    let handles = open_surfaces(&session, cx);
    if handles.is_empty() {
        session.update(cx, |s, _| {
            if let Some(tx) = s.done.take() {
                let _ = tx.send(None);
            }
        });
    } else {
        session.update(cx, |s, _| s.handles = handles);
        #[cfg(debug_assertions)]
        if annotate && crate::debug_hooks::flag(crate::debug_hooks::OVERLAY_ANNOTATE) {
            session.update(cx, |s, cx| s.add_test_annotations(cx));
            if crate::debug_hooks::flag(crate::debug_hooks::OVERLAY_DRAG) {
                test_drag(session.clone(), cx);
            }
            if let Some(key) = crate::debug_hooks::value(crate::debug_hooks::OVERLAY_DRAW) {
                test_draw(session.clone(), key, cx);
            }
        }
        // Debug builds only: auto-confirm after N ms so the overlay lifecycle can be
        // tested without input injection.
        #[cfg(debug_assertions)]
        if let Some(ms) = crate::debug_hooks::parse::<u64>(crate::debug_hooks::OVERLAY_AUTOCONFIRM_MS) {
            let s2 = session.clone();
            let confirm = !crate::debug_hooks::flag(crate::debug_hooks::OVERLAY_SELECT_ONLY);
            cx.spawn(async move |cx| {
                cx.background_executor().timer(std::time::Duration::from_millis(ms)).await;
                s2.update(cx, |s, cx| {
                    if s.mode == OverlayMode::Freehand && s.freehand.is_empty() {
                        // A circle (radius 150) around (300, 250) to exercise the polygon mask.
                        s.freehand = (0..64).map(|i| (i as f32 / 64.0 * std::f32::consts::TAU).sin_cos()).map(|(sn, cs)| (300.0 + 150.0 * cs, 250.0 + 150.0 * sn)).collect();
                    } else if s.mode == OverlayMode::Window && !s.windows.is_empty() {
                        // The topmost window, as if hovered and clicked.
                        s.hovered_window = s.windows.iter().position(|w| !w.part);
                    } else if s.selection.is_none() {
                        s.selection = Some(RectF { x: 100.0, y: 100.0, w: 400.0, h: 300.0 });
                    }
                    if confirm {
                        s.finish(QuickAction::Default, cx);
                    }
                    cx.notify();
                });
            })
            .detach();
        }
    }
    rx
}

/// Open one surface per monitor for `session`.
fn open_surfaces(session: &Entity<Session>, cx: &mut App) -> Vec<AnyWindowHandle> {
    let (mode, shots) = {
        let s = session.read(cx);
        (s.mode, s.shots.clone())
    };
    let displays = cx.displays();
    let mut handles = Vec::new();
    for (index, shot) in shots.iter().enumerate() {
        let mon = shot.monitor.clone();
        let display_id = match_display(&displays, &mon);
        let bounds = crate::ui::window::monitor_area(&mon);
        let make = |surface| {
            #[allow(unused_mut)]
            let mut opts = overlay_options_for(surface, bounds, display_id);
            #[cfg(target_os = "linux")]
            if mode == OverlayMode::Transparent {
                opts.linux_window_background = gpui::LinuxWindowBackground::Transparent;
            }
            opts
        };
        let session2 = session.clone();
        match open_overlay_window(make, cx, move |window, cx| {
            crate::ui::window::trace_first_frame("Capture overlay", window);
            let focus = cx.focus_handle();
            focus.focus(window, cx);
            let (session2, mon) = (session2.clone(), mon.clone());
            cx.new(|cx| {
                cx.observe(&session2, |_, _, cx| cx.notify()).detach();
                OverlayView { session: session2.clone(), monitor: mon, index, focus, tb_bounds: None, drawn: false, shown_at: None, tick_pending: false }
            })
        }) {
            Ok(h) => {
                // Above the taskbar and other always-on-top windows, with the keyboard.
                #[cfg(windows)]
                {
                    let hwnd = h
                        .update(cx, |_, window, _| {
                            if index == 0 {
                                crate::ui::window::raise(window);
                            }
                            win32_handle(window)
                        })
                        .ok()
                        .flatten();
                    // Outside the window update: it moves the window, and gpui handling
                    // that move while the window is borrowed failed ("RefCell already
                    // borrowed") and left the overlay unable to report its result.
                    if let Some(hwnd) = hwnd {
                        cx.spawn(async move |_| captare_capture::raise_overlay(hwnd)).detach();
                    }
                }
                // A desktop-issued activation token (shortcut press, launcher) lets the
                // fullscreen overlay take the keyboard on Mutter, which refuses focus
                // to new windows of a background app otherwise.
                #[cfg(target_os = "linux")]
                if index == 0
                    && captare_capture::overlay_surface() == captare_capture::OverlaySurface::Fullscreen
                    && let Some(token) = captare_capture::hotkeys::take_activation_token()
                {
                    // After the first frame: Mutter ignores activating a surface that is not mapped yet.
                    cx.spawn(async move |cx| {
                        cx.background_executor().timer(std::time::Duration::from_millis(120)).await;
                        let _ = h.update(cx, |_, window, _| log::debug!("overlay activation with token: {}", window.activate_with_token(&token)));
                    })
                    .detach();
                }
                let (m, r) = (&shot.monitor, &shot.monitor.logical);
                log::debug!("{}{mode:?} overlay on {} ({}×{} at {},{}, scale {}, {:?})", crate::trail::current(), m.name, r.w, r.h, r.x, r.y, m.scale, captare_capture::overlay_surface());
                handles.push(h.into())
            }
            Err(e) => log::error!("cannot open overlay on {}: {e:#}", shot.monitor.name),
        }
    }
    if handles.is_empty() {
        log::error!("{}the {mode:?} overlay is on no monitor ({} captured)", crate::trail::current(), shots.len());
    }
    // Debug builds: move the pointer along a line from inside the app (no input
    // injection needed) to measure the overlay's frame rate.
    if crate::debug_hooks::flag(crate::debug_hooks::OVERLAY_GLIDE) {
        let s = session.clone();
        cx.spawn(async move |cx| {
            cx.background_executor().timer(std::time::Duration::from_millis(1500)).await;
            eprintln!("overlay-glide start");
            for i in 0..120 {
                let p = (200.0 + i as f32 * 4.0, 200.0 + i as f32 * 2.0);
                s.update(cx, |s, cx| s.on_move(p, Default::default(), cx));
                cx.background_executor().timer(std::time::Duration::from_micros(16_667)).await;
            }
            eprintln!("overlay-glide end");
        })
        .detach();
    }
    handles
}

/// Debug builds: see [`crate::debug_hooks::OVERLAY_DRAG`].
#[cfg(debug_assertions)]
fn test_drag(session: Entity<Session>, cx: &mut App) {
    let wait = |ms| std::time::Duration::from_millis(ms);
    cx.spawn(async move |cx| {
        cx.background_executor().timer(wait(1500)).await;
        // The sample arrow, bent, and a point on its curve away from the handles.
        let grab = session.update(cx, |s, cx| {
            let i = s.shapes.iter().position(|sh| matches!(sh.kind, ShapeKind::Arrow { .. }))?;
            let sh = &mut s.shapes[i];
            let mid = IPoint::new((sh.start.x + sh.end.x) / 2.0, (sh.start.y + sh.end.y) / 2.0);
            sh.set_bend_through(IPoint::new(mid.x + 40.0, mid.y - 40.0));
            let on = sh.line_points()[10];
            let on = IPoint::new(on.x, on.y);
            s.selected_shape = None;
            s.tool = ATool::Select;
            s.schedule_render(cx);
            Some(on)
        });
        let Some(on) = grab else { return };
        cx.background_executor().timer(wait(1500)).await;
        eprintln!("overlay-drag before");
        cx.background_executor().timer(wait(2500)).await;
        session.update(cx, |s, cx| {
            if let Some(i) = s.shape_at(on) {
                s.selected_shape = Some(i);
                s.adrag = Some(ADrag::Move { index: i, last: on, moved: false });
            }
            cx.notify();
        });
        for i in 1..=40 {
            let p = (on.x + i as f32 * 4.0, on.y + i as f32 * 2.0);
            session.update(cx, |s, cx| s.on_move(p, Default::default(), cx));
            cx.background_executor().timer(wait(16)).await;
        }
        eprintln!("overlay-drag holding");
        cx.background_executor().timer(wait(2500)).await;
        session.update(cx, |s, cx| s.on_up((on.x + 160.0, on.y + 80.0), cx));
        eprintln!("overlay-drag dropped");
        cx.background_executor().timer(wait(2500)).await;
        eprintln!("overlay-drag done");
        session.update(cx, |s, cx| s.cancel(cx));
    })
    .detach();
}

/// Debug builds: see [`crate::debug_hooks::OVERLAY_DRAW`].
#[cfg(debug_assertions)]
fn test_draw(session: Entity<Session>, key: String, cx: &mut App) {
    let wait = |ms| std::time::Duration::from_millis(ms);
    cx.spawn(async move |cx| {
        cx.background_executor().timer(wait(1500)).await;
        let start = session.update(cx, |s, cx| {
            let tool = ATool::ALL.iter().find(|(_, _, _, k)| *k == key.as_str()).map(|t| t.0)?;
            let kind = tool.drag_kind()?;
            s.tool = tool;
            let o = s.layout.primary().map(|m| (m.logical.x as f32, m.logical.y as f32)).unwrap_or_default();
            let at = IPoint::new(o.0 + 600.0, o.1 + 200.0);
            let shape = s.new_shape(kind, at);
            s.selected_shape = None;
            s.adrag = Some(ADrag::Draw(shape));
            s.request_patches(cx);
            cx.notify();
            Some(at)
        });
        let Some(at) = start else { return eprintln!("overlay-draw: no drawing tool {key:?}") };
        eprintln!("overlay-draw start");
        for i in 1..=300 {
            let p = (at.x + i as f32 * 2.0, at.y + i as f32 * 1.2);
            session.update(cx, |s, cx| s.on_move(p, Default::default(), cx));
            cx.background_executor().timer(wait(6)).await;
        }
        eprintln!("overlay-draw holding");
        cx.background_executor().timer(wait(1500)).await;
        session.update(cx, |s, cx| s.on_up((at.x + 600.0, at.y + 360.0), cx));
        eprintln!("overlay-draw dropped");
        cx.background_executor().timer(wait(2000)).await;
        eprintln!("overlay-draw done");
        session.update(cx, |s, cx| s.cancel(cx));
    })
    .detach();
}

pub(crate) fn match_display(displays: &[std::rc::Rc<dyn gpui::PlatformDisplay>], mon: &Monitor) -> Option<gpui::DisplayId> {
    // gpui's ids: from the output's name, on Windows the device name's whole 32-character
    // UTF-16 field.
    #[cfg(not(windows))]
    let name = mon.name.as_bytes();
    #[cfg(windows)]
    let name: &[u8] = &mon.name.encode_utf16().chain(std::iter::repeat(0)).take(32).flat_map(u16::to_be_bytes).collect::<Vec<u8>>();
    let want = uuid::Uuid::new_v5(&uuid::Uuid::NAMESPACE_DNS, name);
    if let Some(d) = displays.iter().find(|d| d.uuid().ok() == Some(want)) {
        return Some(d.id());
    }
    // Fall back to matching the logical origin.
    let area = crate::ui::window::monitor_area(mon);
    displays
        .iter()
        .find(|d| {
            let b = d.bounds();
            f32::from(b.origin.x - area.origin.x).abs() < 2.0 && f32::from(b.origin.y - area.origin.y).abs() < 2.0
        })
        .map(|d| d.id())
}

/// Window options for a surface that covers one monitor above everything else:
/// a layer-shell surface on the overlay layer where the compositor offers layer-shell
/// (KDE, wlroots compositors, niri, COSMIC), a fullscreen toplevel on the monitor's output
/// where it doesn't (GNOME), and an override-redirect popup that takes the keyboard on X11.
/// The raw Win32 handle of a gpui window.
#[cfg(windows)]
pub(crate) fn win32_handle(window: &Window) -> Option<isize> {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    match HasWindowHandle::window_handle(window).map(|h| h.as_raw()) {
        Ok(RawWindowHandle::Win32(w)) => Some(w.hwnd.get()),
        _ => None,
    }
}

pub fn overlay_window_options(bounds: Bounds<Pixels>, display_id: Option<gpui::DisplayId>) -> WindowOptions {
    #[cfg(target_os = "linux")]
    let surface = captare_capture::overlay_surface();
    #[cfg(not(target_os = "linux"))]
    let surface = captare_capture::OverlaySurface::Native;
    overlay_options_for(surface, bounds, display_id)
}

/// [`overlay_window_options`] for an explicit surface kind (used to retry without
/// layer-shell when the compositor refuses it).
pub fn overlay_options_for(surface: captare_capture::OverlaySurface, bounds: Bounds<Pixels>, display_id: Option<gpui::DisplayId>) -> WindowOptions {
    use captare_capture::OverlaySurface;
    #[allow(unused_mut)]
    let mut kind = WindowKind::PopUp;
    let mut window_bounds = WindowBounds::Windowed(bounds);
    match surface {
        #[cfg(target_os = "linux")]
        OverlaySurface::LayerShell => {
            use gpui::layer_shell::{Anchor, KeyboardInteractivity, Layer, LayerShellOptions};
            kind = WindowKind::LayerShell(LayerShellOptions {
                namespace: captare_capture::layer_namespace("captare-overlay"),
                layer: Layer::Overlay,
                anchor: Anchor::TOP | Anchor::BOTTOM | Anchor::LEFT | Anchor::RIGHT,
                // -1: extend under panels instead of being pushed aside by them.
                exclusive_zone: Some(px(-1.0)),
                exclusive_edge: None,
                margin: None,
                keyboard_interactivity: KeyboardInteractivity::Exclusive,
            });
        }
        // An undecorated toplevel made fullscreen on the monitor's output (the vendored
        // gpui backend passes `display_id`'s output to `set_fullscreen`); fullscreen
        // windows sit above panels and get the keyboard focus on Mutter.
        OverlaySurface::Fullscreen => window_bounds = WindowBounds::Fullscreen(bounds),
        _ => {}
    }
    WindowOptions {
        window_bounds: Some(window_bounds),
        titlebar: None,
        focus: true,
        show: true,
        kind,
        is_movable: false,
        is_resizable: false,
        is_minimizable: false,
        display_id,
        app_id: Some(captare_core::APP_ID.to_string()),
        window_min_size: None,
        window_decorations: Some(gpui::WindowDecorations::Client),
        // gpui caps windows it doesn't consider focused to ~30 fps; overlay surfaces
        // (layer-shell, other monitors) often aren't, and the magnifier and crosshair
        // then trail the pointer at ~20 fps. Always draw at the display's rate.
        inactive_frame_interval: None,
        ..Default::default()
    }
}

/// Open an overlay-style window, falling back from layer-shell to a fullscreen toplevel
/// when the compositor refuses the layer surface (the registry probe disagreeing with
/// gpui). `make` builds the options for a surface kind.
pub(crate) fn open_overlay_window<V: 'static + Render>(
    make: impl Fn(captare_capture::OverlaySurface) -> WindowOptions,
    cx: &mut App,
    build: impl Fn(&mut Window, &mut App) -> Entity<V> + Clone + 'static,
) -> anyhow::Result<gpui::WindowHandle<V>> {
    #[cfg(target_os = "linux")]
    let surface = captare_capture::overlay_surface();
    #[cfg(not(target_os = "linux"))]
    let surface = captare_capture::OverlaySurface::Native;
    match cx.open_window(make(surface), build.clone()) {
        Err(e) if surface == captare_capture::OverlaySurface::LayerShell => {
            log::warn!("layer-shell overlay refused ({e:#}); using a fullscreen window instead");
            cx.open_window(make(captare_capture::OverlaySurface::Fullscreen), build)
        }
        r => r,
    }
}

/// What Measure found around the mouse, in the overlay's coordinates.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Edges {
    at: (f32, f32),
    left: f32,
    right: f32,
    top: f32,
    bottom: f32,
    /// In screen pixels.
    size: (u32, u32),
}

#[cfg(test)]
mod annotate_tests {
    use super::*;

    #[test]
    fn steps_are_numbered_again_without_gaps() {
        let step = |n| Shape::new(ShapeKind::Step { number: n }, IPoint::new(0.0, 0.0), IPoint::new(0.0, 0.0), Style::default());
        let mut shapes = vec![step(1), Shape::new(ShapeKind::Rectangle, IPoint::new(0.0, 0.0), IPoint::new(5.0, 5.0), Style::default()), step(3), step(4)];
        annotate::renumber_steps(&mut shapes);
        let numbers: Vec<u32> = shapes.iter().filter_map(|s| if let ShapeKind::Step { number } = s.kind { Some(number) } else { None }).collect();
        assert_eq!(numbers, vec![1, 2, 3]);
    }

    #[test]
    fn balloon_text_fits_inside_the_renderers_padding() {
        // The renderer wraps inside `BALLOON_PAD` × font on each side: never more than the
        // overlay leaves, at any of its sizes and up to 200 % scaling.
        for font in FONT_SIZES.iter().flat_map(|f| [f * 1.0, f * 1.25, f * 1.5, f * 2.0]) {
            assert!(annotate::text_pad(true, font) > font * captare_image::annotate::BALLOON_PAD, "{font}");
        }
        assert_eq!(annotate::text_pad(false, 24.0), 4.0);
    }
}

#[cfg(test)]
mod key_tests {
    use super::ATool;

    #[test]
    fn tool_keys_are_unique_and_not_reserved() {
        let mut seen = std::collections::HashSet::new();
        for (t, _, tip, k) in ATool::ALL {
            assert!(seen.insert(*k), "duplicate overlay key {k} ({t:?})");
            // "m" toggles the magnifier; the tooltip names the key.
            assert_ne!(*k, "m", "{t:?}");
            assert!(tip.ends_with(&format!("({})", k.to_uppercase())), "{tip}");
        }
    }
}
