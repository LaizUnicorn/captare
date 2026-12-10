//! Client-side window decorations, for compositors that draw no title bars (GNOME/Mutter
//! has no xdg-decoration protocol; Weston and other minimal compositors neither).
//!
//! Every decorated window still asks for server-side decorations. Only when the compositor
//! leaves them to the client ([`Decorations::Client`]) does a window's root get wrapped:
//! [`frame`] adds a title bar (icon, title, window buttons), a border and resize edges;
//! [`bare`] adds only the border and resize edges, for windows that merge [`drag_area`] and
//! [`controls`] into their own top bar (main window, editor). With server-side decorations
//! both return the root untouched, so KDE, wlroots compositors and X11 look as before.
//!
//! On Windows every decorated window draws its own title bar in the theme's colours (as
//! ShareX does) instead of the system caption, which shows the Windows accent colour: the
//! window is opened with gpui's hidden title bar and the bar marks gpui's window control
//! areas, so dragging, double-click, the system menu, Snap Layouts on the maximize button
//! and the resize borders all stay native. Windows draws the border and rounds the corners.
//!
//! Menus and popups all over the app are placed in window coordinates, so the content root
//! keeps its origin at the window's top-left corner: no transparent shadow margin around the
//! window (the border marks its edge), and the title bar overlays the root's top padding
//! instead of pushing the root down.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::RwLock;

use gpui::{
    AnyElement, App, Bounds, Decorations, DispatchPhase, Div, ElementId, HitboxBehavior, IntoElement, MouseButton, MouseDownEvent, MouseMoveEvent, Pixels, Point, ResizeEdge,
    SharedString, Stateful, Styled, Tiling, Window, WindowControlArea, WindowDecorations, WindowId, canvas, div, img, point, prelude::*, px, size, svg, transparent_black,
};

use crate::i18n::tr;
use crate::theme::{Theme, with_alpha};
use crate::ui::widgets::ThemeFont;

/// Height of the title bar.
pub const BAR_H: f32 = 36.0;
/// Corner radius of a floating (untiled) window's top corners.
const RADIUS: f32 = 8.0;
/// Width of the invisible resize band along each untiled edge (corners: twice that).
const GRIP: f32 = 6.0;

/// A close-request handler: `true` lets the window close.
type CloseHandler = Rc<dyn Fn(&mut Window, &mut App) -> bool>;

/// Whether a window has edits that were not saved.
type Unsaved = Rc<dyn Fn(&App) -> bool>;

/// What the decorations need to know about one window.
#[derive(Default)]
struct Info {
    title: SharedString,
    /// The close-request handler (see [`on_close`]), run by the close button too.
    on_close: Option<CloseHandler>,
    /// See [`has_edits`].
    unsaved: Option<Unsaved>,
    /// The window was already grown by the title bar's height.
    grown: bool,
}

thread_local! {
    static WINDOWS: RefCell<HashMap<WindowId, Info>> = RefCell::new(HashMap::new());
    static HOOKED: Cell<bool> = const { Cell::new(false) };
    /// Left button pressed on a drag area: the next drag moves the window.
    static DRAG: Cell<bool> = const { Cell::new(false) };
    /// The resize edge under the pointer, to redraw when the cursor must change.
    static EDGE: Cell<Option<ResizeEdge>> = const { Cell::new(None) };
}

/// Forget a window's entry once it closes.
fn hook(cx: &mut App) {
    if HOOKED.with(|h| h.replace(true)) {
        return;
    }
    cx.on_window_closed(|_, id| {
        if let Some(i) = WINDOWS.with(|w| w.borrow_mut().remove(&id)).filter(|i| !i.title.is_empty()) {
            log::debug!("window \"{}\" closed", i.title);
        }
    })
    .detach();
}

fn with_info<R>(window: &Window, f: impl FnOnce(&mut Info) -> R) -> R {
    let id = window.window_handle().window_id();
    WINDOWS.with(|w| f(w.borrow_mut().entry(id).or_default()))
}

/// Set once a window got client-side decorations: later windows are opened taller by
/// the title bar's height (see [`crate::ui::window::open`]).
static SEEN_CLIENT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Whether this compositor left decorations to Captare before.
pub fn seen_client() -> bool {
    SEEN_CLIENT.load(std::sync::atomic::Ordering::Relaxed)
}

/// Remember a new window's title (called by [`crate::ui::window::open`]); `grown`: it
/// was opened with room for the title bar.
pub fn register(window: &Window, title: SharedString, grown: bool, cx: &mut App) {
    hook(cx);
    with_info(window, |i| {
        i.title = title;
        i.grown = grown;
    });
}

/// Set the window's title (platform and our title bar).
pub fn set_title(window: &mut Window, title: &str) {
    window.set_window_title(title);
    with_info(window, |i| i.title = SharedString::from(title.to_string()));
    window.refresh();
}

/// `window.on_window_should_close`, also run by the title bar's close button, so closing
/// from either place behaves the same (dialogs answer "dismissed", the editor saves its
/// preferences, …).
pub fn on_close(window: &Window, cx: &mut App, f: impl Fn(&mut Window, &mut App) -> bool + 'static) {
    hook(cx);
    let f: CloseHandler = Rc::new(f);
    with_info(window, |i| i.on_close = Some(f.clone()));
    window.on_window_should_close(cx, move |w, cx| f(w, cx));
}

/// `f` says whether the window has edits that closing it would lose. Quitting asks about
/// them, since it closes windows without a close request.
pub fn has_edits(window: &Window, f: impl Fn(&App) -> bool + 'static) {
    with_info(window, |i| i.unsaved = Some(Rc::new(f)));
}

/// A window with edits that were not saved (see [`has_edits`]).
pub fn unsaved(cx: &App) -> Option<gpui::AnyWindowHandle> {
    cx.windows().into_iter().find(|w| {
        let f = WINDOWS.with(|m| m.borrow().get(&w.window_id()).and_then(|i| i.unsaved.clone()));
        f.is_some_and(|f| f(cx))
    })
}

/// Close the window the way the compositor's close request does.
pub fn request_close(window: &mut Window, cx: &mut App) {
    let handler = with_info(window, |i| i.on_close.clone());
    if handler.is_none_or(|f| f(window, cx)) {
        window.remove_window();
    }
}

/// `CAPTARE_CSD=client` asks for client-side decorations even where the compositor would
/// draw them (to try them on KDE or wlroots).
pub fn requested() -> WindowDecorations {
    static FORCE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let force = *FORCE.get_or_init(|| std::env::var("CAPTARE_CSD").is_ok_and(|v| v.eq_ignore_ascii_case("client")));
    if force { WindowDecorations::Client } else { WindowDecorations::Server }
}

/// Windows: Captare draws every decorated window's title bar (see the module docs).
const WINDOWS_BAR: bool = cfg!(windows);

/// Whether windows are opened with gpui's hidden system title bar (see
/// [`crate::ui::window::app_window_options`]).
pub fn hides_system_title_bar() -> bool {
    WINDOWS_BAR
}

/// The window's tiled edges when Captare draws its decorations, `None` when the
/// compositor does. On Windows: always (maximized counts as tiled on every edge).
pub fn client(window: &Window) -> Option<Tiling> {
    if WINDOWS_BAR {
        return Some(if window.is_maximized() { Tiling::tiled() } else { Tiling::default() });
    }
    match window.window_decorations() {
        Decorations::Client { tiling } => {
            SEEN_CLIENT.store(true, std::sync::atomic::Ordering::Relaxed);
            Some(tiling)
        }
        Decorations::Server => None,
    }
}

/// Radius of the top-left and top-right corners (0 with server-side decorations or on a
/// tiled edge), for a window's own top bar.
pub fn top_radii(window: &Window) -> (Pixels, Pixels) {
    if WINDOWS_BAR {
        // Windows 11 rounds the window itself.
        return (px(0.0), px(0.0));
    }
    match client(window) {
        Some(t) => (px(if t.top || t.left { 0.0 } else { RADIUS }), px(if t.top || t.right { 0.0 } else { RADIUS })),
        None => (px(0.0), px(0.0)),
    }
}

/// Wrap a window's root (full size, the theme's background) in a title bar, border and
/// resize edges when the window draws its own decorations.
pub fn frame<E: IntoElement + Styled>(root: E, window: &mut Window, cx: &mut App) -> AnyElement {
    let Some(tiling) = client(window) else {
        return root.into_any_element();
    };
    grow_once(window, tiling);
    probe_layout(cx);
    let t = Theme::get(cx).clone();
    let title = with_info(window, |i| i.title.clone());
    let (tl, tr_) = top_radii(window);
    let root = below_bar(root, window);
    let bar = div()
        .id("csd-title-bar")
        .absolute()
        .top_0()
        .left_0()
        .right_0()
        .h(px(BAR_H))
        .flex()
        .items_center()
        .rounded_tl(tl)
        .rounded_tr(tr_)
        .bg(t.bg_alt)
        .border_b_1()
        .border_color(t.border)
        .text_color(t.text)
        .theme_font(&t)
        .text_size(px(t.font_size))
        .occlude()
        .children(controls(Side::Left, window, cx))
        .child(
            drag_area("csd-drag", window)
                .flex_1()
                .min_w_0()
                .h_full()
                .flex()
                .items_center()
                .gap_2()
                .px_3()
                .child(app_icon(16.0))
                .child(div().flex_1().min_w_0().truncate().text_sm().font_weight(gpui::FontWeight::SEMIBOLD).child(title)),
        )
        .children(controls(Side::Right, window, cx));
    let shell = shell(root, &t, window).child(bar);
    if WINDOWS_BAR {
        // Windows draws the border and does the resizing.
        return shell.into_any_element();
    }
    shell.child(border(tiling, &t, window)).child(resize_edges(tiling, window)).into_any_element()
}

/// Border and resize edges only, for a window whose own top bar carries a
/// [`drag_area`] and the [`controls`].
pub fn bare<E: IntoElement + Styled>(root: E, window: &mut Window, cx: &mut App) -> AnyElement {
    let Some(tiling) = client(window) else {
        return root.into_any_element();
    };
    probe_layout(cx);
    let t = Theme::get(cx).clone();
    if WINDOWS_BAR {
        return shell(root, &t, window).into_any_element();
    }
    shell(root, &t, window).child(border(tiling, &t, window)).child(resize_edges(tiling, window)).into_any_element()
}

/// The window's background behind the root (which turns transparent, so the rounded top
/// corners show).
fn shell<E: IntoElement + Styled>(root: E, t: &Theme, window: &Window) -> Div {
    let (tl, tr_) = top_radii(window);
    div().relative().size_full().rounded_tl(tl).rounded_tr(tr_).bg(t.bg).child(root.bg(transparent_black()))
}

/// 1 px border on the untiled edges, drawn over everything.
fn border(tiling: Tiling, t: &Theme, window: &Window) -> Div {
    let (tl, tr_) = top_radii(window);
    // No shadow marks the edge (see the module docs): in the dark theme the border is
    // lighter than the theme's, so a dialog stands out from a dark window under it.
    let mut d = div().absolute().top_0().left_0().size_full().rounded_tl(tl).rounded_tr(tr_).border_color(if t.dark { with_alpha(t.text, 0.22) } else { t.border });
    if !tiling.top {
        d = d.border_t_1();
    }
    if !tiling.bottom {
        d = d.border_b_1();
    }
    if !tiling.left {
        d = d.border_l_1();
    }
    if !tiling.right {
        d = d.border_r_1();
    }
    d
}

/// The root's top padding grows by the title bar's height: the bar overlays that padding,
/// so the content starts below it while absolutely placed children (menus, popups) keep
/// window coordinates.
fn below_bar<E: Styled>(mut root: E, window: &Window) -> E {
    use gpui::{AbsoluteLength, DefiniteLength};
    let style = root.style();
    let own = match style.padding.top {
        Some(DefiniteLength::Absolute(AbsoluteLength::Pixels(p))) => p,
        Some(DefiniteLength::Absolute(AbsoluteLength::Rems(r))) => r.to_pixels(window.rem_size()),
        _ => px(0.0),
    };
    style.padding.top = Some(DefiniteLength::Absolute(AbsoluteLength::Pixels(own + px(BAR_H))));
    root
}

/// The first window that finds out the compositor draws no decorations was sized for
/// its content only: grow it once by the title bar's height, after its first frame (an
/// earlier resize is overridden by the initial configure). Later windows open with room
/// for the bar.
fn grow_once(window: &mut Window, tiling: Tiling) {
    // Windows: opened with room for the bar (`crate::ui::window::open`).
    if WINDOWS_BAR || tiling.is_tiled() || with_info(window, |i| std::mem::replace(&mut i.grown, true)) {
        return;
    }
    window.on_next_frame(|window, _| {
        let s = window.viewport_size();
        window.resize(size(s.width, s.height + px(BAR_H)));
    });
}

/// The resize edge or corner at `p` in a window of `size`, if any.
fn edge_at(p: Point<Pixels>, size: gpui::Size<Pixels>, tiling: Tiling) -> Option<ResizeEdge> {
    let (x, y, w, h) = (f32::from(p.x), f32::from(p.y), f32::from(size.width), f32::from(size.height));
    let corner = GRIP * 2.0;
    let top = !tiling.top && y < GRIP;
    let bottom = !tiling.bottom && y >= h - GRIP;
    let left = !tiling.left && x < GRIP;
    let right = !tiling.right && x >= w - GRIP;
    let near_top = !tiling.top && y < corner;
    let near_bottom = !tiling.bottom && y >= h - corner;
    let near_left = !tiling.left && x < corner;
    let near_right = !tiling.right && x >= w - corner;
    Some(match () {
        _ if (top || left) && near_top && near_left => ResizeEdge::TopLeft,
        _ if (top || right) && near_top && near_right => ResizeEdge::TopRight,
        _ if (bottom || left) && near_bottom && near_left => ResizeEdge::BottomLeft,
        _ if (bottom || right) && near_bottom && near_right => ResizeEdge::BottomRight,
        _ if top => ResizeEdge::Top,
        _ if bottom => ResizeEdge::Bottom,
        _ if left => ResizeEdge::Left,
        _ if right => ResizeEdge::Right,
        _ => return None,
    })
}

/// Invisible resize bands along the untiled edges: resize cursor while hovered, a press
/// starts a compositor-driven resize (before the content under it sees the press).
fn resize_edges(tiling: Tiling, window: &Window) -> impl IntoElement {
    let resizable = window.is_resizable();
    canvas(
        |_, window, _| window.insert_hitbox(Bounds::new(point(px(0.0), px(0.0)), window.viewport_size()), HitboxBehavior::Normal),
        move |_, hitbox, window, _| {
            if !resizable {
                return;
            }
            if let Some(edge) = edge_at(window.mouse_position(), window.viewport_size(), tiling) {
                window.set_cursor_style(edge.into(), &hitbox);
            }
            window.on_mouse_event(move |ev: &MouseDownEvent, phase, window, cx| {
                if phase != DispatchPhase::Capture || ev.button != MouseButton::Left {
                    return;
                }
                if let Some(edge) = edge_at(ev.position, window.viewport_size(), tiling) {
                    cx.stop_propagation();
                    window.start_window_resize(edge);
                }
            });
            window.on_mouse_event(move |ev: &MouseMoveEvent, phase, window, _| {
                if phase != DispatchPhase::Capture {
                    return;
                }
                let edge = edge_at(ev.position, window.viewport_size(), tiling);
                if EDGE.with(|e| e.replace(edge)) != edge {
                    window.refresh();
                }
            });
        },
    )
    .absolute()
    .top_0()
    .left_0()
    .size_full()
}

/// A part of a top bar that moves the window when dragged, maximizes or restores it on
/// double-click and opens the window menu on right-click. Inert with server-side
/// decorations.
pub fn drag_area(id: impl Into<ElementId>, window: &Window) -> Stateful<Div> {
    let d = div().id(id);
    if WINDOWS_BAR {
        // A caption area for Windows: native drag, double-click, Aero Snap and system menu.
        return d.window_control_area(WindowControlArea::Drag);
    }
    if client(window).is_none() {
        return d;
    }
    d.on_mouse_down(MouseButton::Left, |ev: &MouseDownEvent, window, _| {
        if ev.click_count >= 2 {
            DRAG.with(|d| d.set(false));
            if window.is_resizable() {
                window.zoom_window();
            }
        } else {
            DRAG.with(|d| d.set(true));
        }
    })
    .on_mouse_up(MouseButton::Left, |_, _, _| DRAG.with(|d| d.set(false)))
    .on_mouse_move(|ev: &MouseMoveEvent, window, _| {
        if ev.dragging() && DRAG.with(|d| d.replace(false)) {
            window.start_window_move();
        }
    })
    .on_mouse_down(MouseButton::Right, |ev: &MouseDownEvent, window, _| {
        if window.window_controls().window_menu {
            window.show_window_menu(ev.position);
        }
    })
}

/// The app icon (title bars).
pub fn app_icon(size_px: f32) -> impl IntoElement {
    thread_local! {
        static ICON: std::sync::Arc<gpui::RenderImage> = crate::images::into_render(crate::icon::draw(64, false));
    }
    img(gpui::ImageSource::Render(ICON.with(|i| i.clone()))).flex_none().size(px(size_px))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Button {
    Minimize,
    Maximize,
    Close,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    Left,
    Right,
}

/// The desktop's title bar button layout: buttons left and right of the title.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Layout {
    left: Vec<Button>,
    right: Vec<Button>,
}

impl Default for Layout {
    fn default() -> Self {
        Layout { left: Vec::new(), right: vec![Button::Minimize, Button::Maximize, Button::Close] }
    }
}

/// Parse GNOME's `button-layout` (`"appmenu:minimize,maximize,close"`); entries other
/// than the three window buttons (appmenu, icon, menu, spacer) are skipped.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn parse_layout(s: &str) -> Option<Layout> {
    let (l, r) = s.trim().split_once(':')?;
    let list = |side: &str| {
        side.split(',')
            .filter_map(|b| match b.trim() {
                "minimize" => Some(Button::Minimize),
                "maximize" => Some(Button::Maximize),
                "close" => Some(Button::Close),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    Some(Layout { left: list(l), right: list(r) })
}

static LAYOUT: RwLock<Option<Layout>> = RwLock::new(None);

/// Read the desktop's button layout once (the Settings portal's
/// `org.gnome.desktop.wm.preferences button-layout`), the first time a window draws
/// its own decorations.
fn probe_layout(cx: &mut App) {
    thread_local!(static STARTED: Cell<bool> = const { Cell::new(false) });
    if STARTED.with(|s| s.replace(true)) {
        return;
    }
    let task = cx.background_spawn(async {
        #[cfg(target_os = "linux")]
        {
            let v = captare_capture::services::portal_setting("org.gnome.desktop.wm.preferences", "button-layout")?;
            let s: String = v.try_into().ok()?;
            parse_layout(&s)
        }
        #[cfg(not(target_os = "linux"))]
        None::<Layout>
    });
    cx.spawn(async move |cx| {
        if let Some(layout) = task.await {
            log::debug!("title bar button layout: {layout:?}");
            if let Ok(mut l) = LAYOUT.write() {
                *l = Some(layout);
            }
            cx.update(|cx| cx.refresh_windows());
        }
    })
    .detach();
}

/// The window buttons on one side of a top bar (`None` when that side has none).
pub fn controls(side: Side, window: &Window, cx: &App) -> Option<Div> {
    client(window)?;
    let layout = LAYOUT.read().ok().and_then(|l| l.clone()).unwrap_or_default();
    let wc = window.window_controls();
    let buttons: Vec<Button> = match side {
        Side::Left => layout.left,
        Side::Right => layout.right,
    }
    .into_iter()
    .filter(|b| match b {
        Button::Minimize => wc.minimize && window.is_minimizable(),
        Button::Maximize => wc.maximize && window.is_resizable(),
        Button::Close => true,
    })
    .collect();
    if buttons.is_empty() {
        return None;
    }
    let t = Theme::get(cx);
    let maximized = window.is_maximized();
    if WINDOWS_BAR {
        return Some(windows_controls(&buttons, maximized, t));
    }
    let mut row = div().flex_none().flex().items_center().gap_2().px_2();
    for b in buttons {
        let (id, icon, tip) = match b {
            Button::Minimize => ("csd-minimize", "window-minimize", tr("Minimize")),
            Button::Maximize if maximized => ("csd-maximize", "window-restore", tr("Restore")),
            Button::Maximize => ("csd-maximize", "window-maximize", tr("Maximize")),
            Button::Close => ("csd-close", "window-close", tr("Close")),
        };
        let (bg, hover) = (with_alpha(t.text, 0.08), with_alpha(t.text, 0.16));
        row = row.child(
            div()
                .id(id)
                .size(px(24.0))
                .flex_none()
                .flex()
                .items_center()
                .justify_center()
                .rounded_full()
                .bg(bg)
                .hover(move |s| s.bg(hover))
                .active(|s| s.opacity(0.7))
                .tooltip(crate::ui::widgets::tooltip_text(tip))
                // The window's own icon set: the desktop icon theme may lack these.
                .child(svg().path(format!("icons/{icon}.svg")).size(px(14.0)).flex_none().text_color(t.text))
                .on_click(move |_, window, cx| match b {
                    Button::Minimize => window.minimize_window(),
                    Button::Maximize => window.zoom_window(),
                    Button::Close => request_close(window, cx),
                }),
        );
    }
    Some(row)
}

/// Windows-style caption buttons: full-height 46 px cells, the close button turning red
/// on hover. They are gpui window control areas, so Windows itself handles the clicks
/// (closing goes through the window's close handler) and shows Snap Layouts over
/// maximize.
fn windows_controls(buttons: &[Button], maximized: bool, t: &Theme) -> Div {
    let mut row = div().flex_none().flex().h_full().items_stretch();
    for &b in buttons {
        let (id, icon, area) = match b {
            Button::Minimize => ("csd-minimize", "window-minimize", WindowControlArea::Min),
            Button::Maximize if maximized => ("csd-maximize", "window-restore", WindowControlArea::Max),
            Button::Maximize => ("csd-maximize", "window-maximize", WindowControlArea::Max),
            Button::Close => ("csd-close", "window-close", WindowControlArea::Close),
        };
        let close = b == Button::Close;
        let hover_bg = if close { gpui::rgb(0xc42b1c) } else { with_alpha(t.text, 0.09) };
        let (text, white) = (t.text, gpui::white());
        row = row.child(
            div()
                .id(id)
                .group(id)
                .w(px(46.0))
                .flex_none()
                .flex()
                .items_center()
                .justify_center()
                .window_control_area(area)
                .hover(move |s| s.bg(hover_bg))
                .active(|s| s.opacity(0.8))
                .child(
                    svg()
                        .path(format!("icons/{icon}.svg"))
                        .size(px(14.0))
                        .flex_none()
                        .text_color(text)
                        .when(close, |s| s.group_hover(id, move |s| s.text_color(white))),
                ),
        );
    }
    row
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn button_layouts() {
        assert_eq!(parse_layout("appmenu:close"), Some(Layout { left: vec![], right: vec![Button::Close] }));
        assert_eq!(parse_layout("close,minimize,maximize:appmenu"), Some(Layout { left: vec![Button::Close, Button::Minimize, Button::Maximize], right: vec![] }));
        assert_eq!(parse_layout(":minimize,maximize,close").unwrap(), Layout::default());
        assert_eq!(parse_layout("nonsense"), None);
    }

    #[test]
    fn resize_edges() {
        let s = size(px(400.0), px(300.0));
        let free = Tiling::default();
        assert_eq!(edge_at(point(px(1.0), px(1.0)), s, free), Some(ResizeEdge::TopLeft));
        assert_eq!(edge_at(point(px(8.0), px(2.0)), s, free), Some(ResizeEdge::TopLeft));
        assert_eq!(edge_at(point(px(200.0), px(2.0)), s, free), Some(ResizeEdge::Top));
        assert_eq!(edge_at(point(px(399.0), px(150.0)), s, free), Some(ResizeEdge::Right));
        assert_eq!(edge_at(point(px(398.0), px(299.0)), s, free), Some(ResizeEdge::BottomRight));
        assert_eq!(edge_at(point(px(200.0), px(150.0)), s, free), None);
        // Tiled edges have no resize band.
        let left = Tiling { left: true, ..Default::default() };
        assert_eq!(edge_at(point(px(1.0), px(150.0)), s, left), None);
        assert_eq!(edge_at(point(px(1.0), px(1.0)), s, left), Some(ResizeEdge::Top));
        assert_eq!(edge_at(point(px(1.0), px(1.0)), s, Tiling::tiled()), None);
    }
}
