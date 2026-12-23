//! Popover menus: the main window's sidebar flyouts and right-click context menus.
//!
//! A menu is described by a tree of [`MenuItem`]s that the owning view rebuilds on every
//! render (so checkmarks always reflect the current config). [`render`] turns that tree
//! plus a [`MenuState`] (which submenus are open, where the menu is anchored) into
//! absolutely positioned panels meant to be added as the LAST children of a
//! `relative()` window root, so they paint above everything else.
//!
//! Every row has a fixed height, so panel sizes and submenu offsets are computed
//! up front and menus are kept inside the window (submenus flip left and shift up near
//! the edges; panels taller than the window scroll).

use std::cell::RefCell;
use std::rc::Rc;

use gpui::{AnyElement, App, ElementId, Entity, MouseButton, Pixels, Point, Rgba, ScrollHandle, SharedString, Window, div, prelude::*, px};

use crate::theme::{Theme, with_alpha};
use crate::ui::widgets::icon;

/// Height of an action or submenu row.
pub fn row_h() -> f32 {
    crate::theme::room(32.0, 26.0)
}
const SEP_H: f32 = 9.0;
fn header_h() -> f32 {
    crate::theme::room(28.0, 24.0)
}
/// Panel padding (inside the 1 px border).
const PAD: f32 = 4.0;
/// Minimum distance between a panel and the window edge.
const MARGIN: f32 = 6.0;
const COL_GAP: f32 = 4.0;

pub type Run = Rc<dyn Fn(&mut Window, &mut App)>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    Muted,
    Accent,
    Warning,
}

#[derive(Clone)]
pub struct Action {
    pub icon: Option<&'static str>,
    pub label: SharedString,
    pub detail: Option<(SharedString, Tone)>,
    pub shortcut: Option<SharedString>,
    /// `Some` for checkable items; `Some(true)` draws a checkmark.
    pub checked: Option<bool>,
    /// Keep the menu open after running (checklists, confirmations).
    pub keep_open: bool,
    pub danger: bool,
    /// Off: drawn faded, and clicking does nothing.
    pub enabled: bool,
    pub run: Run,
}

#[derive(Clone)]
pub enum MenuItem {
    Action(Action),
    /// A row that opens `items` on hover. With `run`, clicking the row also runs it
    /// (and keeps the menu open), e.g. a checkable task that has options.
    Submenu {
        icon: Option<&'static str>,
        label: SharedString,
        detail: Option<(SharedString, Tone)>,
        checked: Option<bool>,
        run: Option<Run>,
        items: Vec<MenuItem>,
    },
    Separator,
    Header(SharedString),
    /// Side-by-side columns of items (a wide categorized panel). Only allowed at the top
    /// level of a panel; columns hold actions, headers and separators.
    Columns(Vec<Vec<MenuItem>>),
}

impl MenuItem {
    pub fn action(label: impl Into<SharedString>, run: impl Fn(&mut Window, &mut App) + 'static) -> Self {
        MenuItem::Action(Action { icon: None, label: label.into(), detail: None, shortcut: None, checked: None, keep_open: false, danger: false, enabled: true, run: Rc::new(run) })
    }

    pub fn submenu(label: impl Into<SharedString>, items: Vec<MenuItem>) -> Self {
        MenuItem::Submenu { icon: None, label: label.into(), detail: None, checked: None, run: None, items }
    }

    pub fn header(label: impl Into<SharedString>) -> Self {
        MenuItem::Header(label.into())
    }

    pub fn icon(mut self, name: &'static str) -> Self {
        match &mut self {
            MenuItem::Action(a) => a.icon = Some(name),
            MenuItem::Submenu { icon, .. } => *icon = Some(name),
            _ => {}
        }
        self
    }

    pub fn detail(self, text: impl Into<SharedString>) -> Self {
        self.detail_tone(text, Tone::Muted)
    }

    pub fn detail_tone(mut self, text: impl Into<SharedString>, tone: Tone) -> Self {
        match &mut self {
            MenuItem::Action(a) => a.detail = Some((text.into(), tone)),
            MenuItem::Submenu { detail, .. } => *detail = Some((text.into(), tone)),
            _ => {}
        }
        self
    }

    pub fn shortcut(mut self, s: Option<impl Into<SharedString>>) -> Self {
        if let MenuItem::Action(a) = &mut self {
            a.shortcut = s.map(Into::into);
        }
        self
    }

    pub fn checked(mut self, on: bool) -> Self {
        match &mut self {
            MenuItem::Action(a) => a.checked = Some(on),
            MenuItem::Submenu { checked, .. } => *checked = Some(on),
            _ => {}
        }
        self
    }

    /// For a submenu row: run `f` when the row itself is clicked (the menu stays open).
    pub fn on_click(mut self, f: impl Fn(&mut Window, &mut App) + 'static) -> Self {
        if let MenuItem::Submenu { run, .. } = &mut self {
            *run = Some(Rc::new(f));
        }
        self
    }

    pub fn keep_open(mut self, keep: bool) -> Self {
        if let MenuItem::Action(a) = &mut self {
            a.keep_open = keep;
        }
        self
    }

    pub fn danger(mut self, on: bool) -> Self {
        if let MenuItem::Action(a) = &mut self {
            a.danger = on;
        }
        self
    }

    pub fn enabled(mut self, on: bool) -> Self {
        if let MenuItem::Action(a) = &mut self {
            a.enabled = on;
        }
        self
    }

    fn height(&self) -> f32 {
        match self {
            MenuItem::Action(_) | MenuItem::Submenu { .. } => row_h(),
            MenuItem::Separator => SEP_H,
            MenuItem::Header(_) => header_h(),
            MenuItem::Columns(cols) => cols.iter().map(|c| content_height(c)).fold(0.0, f32::max),
        }
    }
}

/// Where the top-level panel goes.
#[derive(Clone, Copy, Debug)]
pub enum Anchor {
    /// Context menu: top-left corner at the pointer (flipped near the edges).
    Point(Point<Pixels>),
    /// Flyout: left edge at `left`, first row aligned with a row whose top is `top`.
    Beside { left: f32, top: f32 },
}

/// Open/closed state of one menu, owned by the view that shows it.
pub struct MenuState<K> {
    pub open: Option<K>,
    pub anchor: Anchor,
    /// Index of the open submenu at each level.
    pub path: Vec<usize>,
    scrolls: RefCell<Vec<ScrollHandle>>,
}

impl<K: PartialEq> MenuState<K> {
    pub fn new() -> Self {
        MenuState { open: None, anchor: Anchor::Beside { left: 0.0, top: 0.0 }, path: vec![], scrolls: RefCell::new(vec![]) }
    }

    pub fn show(&mut self, key: K, anchor: Anchor) {
        self.open = Some(key);
        self.anchor = anchor;
        self.path.clear();
        self.scrolls.borrow_mut().clear();
    }

    pub fn close(&mut self) {
        self.open = None;
        self.path.clear();
    }

    pub fn is_open(&self) -> bool {
        self.open.is_some()
    }

    fn scroll(&self, level: usize) -> ScrollHandle {
        let mut s = self.scrolls.borrow_mut();
        while s.len() <= level {
            s.push(ScrollHandle::new());
        }
        s[level].clone()
    }
}

impl<K: PartialEq> Default for MenuState<K> {
    fn default() -> Self {
        Self::new()
    }
}

fn content_height(items: &[MenuItem]) -> f32 {
    items.iter().map(MenuItem::height).sum()
}

fn text_w(s: &str, px_per_char: f32) -> f32 {
    // CJK (translated labels) is about twice as wide per character.
    let wide = |c: char| matches!(c as u32, 0x1100..=0x115F | 0x2E80..=0xA4CF | 0xAC00..=0xD7A3 | 0xF900..=0xFAFF | 0xFE30..=0xFE4F | 0xFF00..=0xFF60);
    s.chars().map(|c| if wide(c) { 1.8 } else { 1.0 }).sum::<f32>() * px_per_char
}

fn item_width(it: &MenuItem) -> f32 {
    // 8 px row padding each side, 18 px icon slot + 8 px gap.
    let base = 16.0 + 26.0;
    match it {
        MenuItem::Action(a) => {
            base + text_w(&a.label, 7.3)
                + a.detail.as_ref().map(|(d, _)| 14.0 + text_w(d, 6.6)).unwrap_or(0.0)
                + a.shortcut.as_ref().map(|s| 24.0 + text_w(s, 6.6)).unwrap_or(0.0)
                + 8.0
        }
        MenuItem::Submenu { label, detail, .. } => base + text_w(label, 7.3) + detail.as_ref().map(|(d, _)| 14.0 + text_w(d, 6.6)).unwrap_or(0.0) + 30.0,
        MenuItem::Header(h) => text_w(h, 7.0) + 60.0,
        MenuItem::Separator => 0.0,
        MenuItem::Columns(cols) => cols.iter().map(|c| column_width(c)).sum::<f32>() + COL_GAP * (cols.len().saturating_sub(1)) as f32,
    }
}

fn column_width(items: &[MenuItem]) -> f32 {
    items.iter().map(item_width).fold(0.0, f32::max).clamp(200.0, 280.0)
}

fn panel_width(items: &[MenuItem]) -> f32 {
    let has_cols = items.iter().any(|i| matches!(i, MenuItem::Columns(_)));
    let w = items.iter().map(item_width).fold(0.0, f32::max);
    let inner = if has_cols { w } else { w.clamp(196.0, 420.0) };
    inner + 2.0 * PAD + 2.0
}

/// Render the open menu: a transparent backdrop (starting at `backdrop_left`, so a
/// sidebar to its left stays interactive) followed by one panel per open level.
/// `get` maps the owning view to its [`MenuState`].
pub fn render<V: 'static, K: PartialEq + 'static>(
    items: &[MenuItem],
    state: &MenuState<K>,
    backdrop_left: f32,
    window: &Window,
    entity: &Entity<V>,
    get: fn(&mut V) -> &mut MenuState<K>,
    t: &Theme,
) -> Vec<AnyElement> {
    let vs = window.viewport_size();
    let (vw, vh) = (f32::from(vs.width), f32::from(vs.height));
    let mut out = Vec::new();

    let close = {
        let ent = entity.clone();
        move |_: &gpui::MouseDownEvent, _: &mut Window, cx: &mut App| {
            ent.update(cx, |v, cx| {
                get(v).close();
                cx.notify();
            });
        }
    };
    out.push(
        div()
            .id("menu-backdrop")
            .absolute()
            .top_0()
            .bottom_0()
            .right_0()
            .left(px(backdrop_left))
            .occlude()
            .on_mouse_down(MouseButton::Left, close.clone())
            .on_mouse_down(MouseButton::Right, close.clone())
            .on_mouse_down(MouseButton::Middle, close)
            .into_any_element(),
    );

    let mut level_items: &[MenuItem] = items;
    let mut level = 0usize;
    // Geometry of the parent panel and the row that opened this level.
    let mut parent: Option<(f32, f32, f32)> = None; // (panel left, panel width, row top)
    loop {
        let w = panel_width(level_items);
        let full_h = content_height(level_items) + 2.0 * PAD + 2.0;
        let max_h = (vh - 2.0 * MARGIN).max(row_h() + 2.0 * PAD + 2.0);
        let h = full_h.min(max_h);
        let (left, top) = match parent {
            None => match state.anchor {
                Anchor::Point(p) => {
                    let (x, y) = (f32::from(p.x), f32::from(p.y));
                    let left = if x + w > vw - MARGIN { x - w } else { x };
                    let top = if y + h > vh - MARGIN { vh - MARGIN - h } else { y };
                    (left, top)
                }
                Anchor::Beside { left, top } => (left.min(vw - MARGIN - w), (top - PAD - 1.0).min(vh - MARGIN - h)),
            },
            Some((pl, pw, row_top)) => {
                let right = pl + pw - 2.0;
                let room_right = vw - MARGIN - right;
                let room_left = pl + 2.0 - MARGIN;
                let left = if w <= room_right {
                    right
                } else if w <= room_left {
                    pl - w + 2.0
                } else if room_right >= room_left {
                    // Fits on neither side: stay on the roomier side, overlapping the
                    // parent only as much as needed.
                    vw - MARGIN - w
                } else {
                    MARGIN
                };
                (left, (row_top - PAD - 1.0).min(vh - MARGIN - h))
            }
        };
        let (left, top) = (left.max(MARGIN), top.max(MARGIN));
        let scroll = state.scroll(level);
        let prefix: Vec<usize> = state.path.iter().take(level).copied().collect();
        let open_idx = state.path.get(level).copied();
        let mut panel = div()
            .id(ElementId::Name(format!("menu-panel-{level}").into()))
            .absolute()
            .left(px(left))
            .top(px(top))
            .w(px(w))
            .max_h(px(max_h))
            .overflow_y_scroll()
            .track_scroll(&scroll)
            .occlude()
            .flex()
            .flex_col()
            .p(px(PAD))
            .rounded(px(t.radius + 2.0))
            .bg(t.bg)
            .border_1()
            .border_color(t.border)
            .shadow_lg()
            .text_sm()
            .text_color(t.text)
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation());
        for (i, it) in level_items.iter().enumerate() {
            panel = panel.child(render_item(it, level, i, &prefix, open_idx == Some(i), entity, get, t));
        }
        out.push(panel.child(crate::ui::scroll::bar(("menu-bar", level), &scroll)).into_any_element());

        // Descend into the open submenu, if any.
        let Some(idx) = open_idx else { break };
        let Some(MenuItem::Submenu { items: sub, .. }) = level_items.get(idx) else {
            break;
        };
        let scrolled = if full_h > h { f32::from(scroll.offset().y) } else { 0.0 };
        let row_top = top + 1.0 + PAD + content_height(&level_items[..idx]) + scrolled;
        parent = Some((left, w, row_top));
        level_items = sub;
        level += 1;
    }
    out
}

#[allow(clippy::too_many_arguments)]
fn render_item<V: 'static, K: PartialEq + 'static>(
    it: &MenuItem,
    level: usize,
    i: usize,
    prefix: &[usize],
    is_open: bool,
    entity: &Entity<V>,
    get: fn(&mut V) -> &mut MenuState<K>,
    t: &Theme,
) -> AnyElement {
    let id = |kind: &str| ElementId::Name(format!("menu-{kind}-{level}-{}-{i}", prefix.iter().map(|x| x.to_string()).collect::<Vec<_>>().join(".")).into());
    match it {
        MenuItem::Separator => div().h(px(SEP_H)).flex_none().flex().items_center().px_1().child(div().h(px(1.0)).w_full().bg(with_alpha(t.border, 0.8))).into_any_element(),
        MenuItem::Header(label) => div()
            .h(px(header_h()))
            .flex_none()
            .flex()
            .items_center()
            .gap_2()
            .px_2()
            .child(div().flex_1().h(px(1.0)).bg(with_alpha(t.border, 0.6)))
            .child(div().text_xs().font_weight(gpui::FontWeight::SEMIBOLD).text_color(t.text_muted).child(label.to_uppercase()))
            .child(div().flex_1().h(px(1.0)).bg(with_alpha(t.border, 0.6)))
            .into_any_element(),
        MenuItem::Columns(cols) => {
            let mut d = div().flex().flex_none().gap(px(COL_GAP));
            for (c, col) in cols.iter().enumerate() {
                let mut cd = div().flex().flex_col().w(px(column_width(col)));
                for (j, it) in col.iter().enumerate() {
                    // Columns never hold submenus; give each cell a unique index.
                    cd = cd.child(render_item(it, level, 1000 * (c + 1) + j, prefix, false, entity, get, t));
                }
                d = d.child(cd);
            }
            d.into_any_element()
        }
        MenuItem::Action(a) => {
            let ent = entity.clone();
            let hover_prefix = prefix.to_vec();
            let ent2 = entity.clone();
            let a2 = a.clone();
            let lead = lead_icon(a.checked, a.icon, if a.danger { t.danger } else { t.text_muted }, t);
            row_base(id("item"), t)
                .on_hover(move |hovered, _, cx| {
                    if *hovered {
                        set_path(&ent, get, hover_prefix.clone(), cx);
                    }
                })
                .when(!a.enabled, |d| d.opacity(0.45).cursor_default())
                .on_click(move |_, window, cx| {
                    if !a2.enabled {
                        log::debug!("{}menu: {} is unavailable", crate::trail::current(), a2.label);
                        return;
                    }
                    log::info!("{}menu: {}", crate::trail::current(), a2.label);
                    if !a2.keep_open {
                        ent2.update(cx, |v, cx| {
                            get(v).close();
                            cx.notify();
                        });
                    }
                    (a2.run)(window, cx);
                    ent2.update(cx, |_, cx| cx.notify());
                })
                .child(lead_slot(lead))
                .child(div().flex_1().min_w_0().truncate().when(a.danger, |d| d.text_color(t.danger)).child(a.label.clone()))
                .children(a.detail.clone().map(|(d, tone)| detail_el(d, tone, t)))
                .children(a.shortcut.clone().map(|s| div().flex_none().pl_4().text_xs().text_color(t.text_muted).child(s)))
                .into_any_element()
        }
        MenuItem::Submenu { icon: ic, label, detail, checked, run, .. } => {
            let mut path = prefix.to_vec();
            path.push(i);
            let (ent, ent2, p2) = (entity.clone(), entity.clone(), path.clone());
            let run = run.clone();
            let label2 = label.clone();
            row_base(id("sub"), t)
                .when(is_open, |d| d.bg(t.surface_hover))
                .on_hover(move |hovered, _, cx| {
                    if *hovered {
                        set_path(&ent, get, path.clone(), cx);
                    }
                })
                .on_click(move |_, window, cx| {
                    set_path(&ent2, get, p2.clone(), cx);
                    if let Some(run) = &run {
                        log::info!("{}menu: {label2}", crate::trail::current());
                        run(window, cx);
                        ent2.update(cx, |_, cx| cx.notify());
                    }
                })
                .child(lead_slot(lead_icon(*checked, *ic, t.text_muted, t)))
                .child(div().flex_1().min_w_0().truncate().child(label.clone()))
                .children(detail.clone().map(|(d, tone)| detail_el(d, tone, t)))
                .child(icon("chevron-right", t.text_muted, 14.0))
                .into_any_element()
        }
    }
}

fn row_base(id: ElementId, t: &Theme) -> gpui::Stateful<gpui::Div> {
    let hover = t.surface_hover;
    div()
        .id(id)
        .h(px(row_h()))
        .flex_none()
        .flex()
        .items_center()
        .gap_2()
        .px_2()
        .rounded(px((t.radius - 2.0).max(2.0)))
        .cursor_pointer()
        .whitespace_nowrap()
        .hover(move |s| s.bg(hover))
}

/// The leading icon: a checked item with an icon shows it highlighted (as in ShareX),
/// one without an icon shows a check mark.
pub fn lead_icon(checked: Option<bool>, ic: Option<&'static str>, color: Rgba, t: &Theme) -> AnyElement {
    match (checked, ic) {
        (Some(true), Some(ic)) => div()
            .size(px(20.0))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(4.0))
            .bg(with_alpha(t.accent, 0.18))
            .border_1()
            .border_color(with_alpha(t.accent, 0.55))
            .child(icon(ic, t.accent, 14.0))
            .into_any_element(),
        (Some(true), None) => icon("check", t.accent, 16.0).into_any_element(),
        (_, Some(ic)) => icon(ic, color, 16.0).into_any_element(),
        _ => div().into_any_element(),
    }
}

pub fn lead_slot(child: AnyElement) -> gpui::Div {
    div().w(px(18.0)).flex_none().flex().items_center().justify_center().child(child)
}

pub fn detail_el(text: SharedString, tone: Tone, t: &Theme) -> gpui::Div {
    let color: Rgba = match tone {
        Tone::Muted => t.text_muted,
        Tone::Accent => t.accent,
        Tone::Warning => t.warning,
    };
    div().flex_none().max_w(px(180.0)).truncate().pl_2().text_xs().text_color(color).child(text)
}

fn set_path<V: 'static, K: PartialEq + 'static>(ent: &Entity<V>, get: fn(&mut V) -> &mut MenuState<K>, path: Vec<usize>, cx: &mut App) {
    ent.update(cx, |v, cx| {
        let s = get(v);
        if s.is_open() && s.path != path {
            s.path = path;
            cx.notify();
        }
    });
}
