//! Small styled building blocks shared by every window.

use std::borrow::Cow;

use gpui::{App, AssetSource, Div, ElementId, Hsla, IntoElement, Rgba, SharedString, Stateful, Window, div, prelude::*, px, svg};
use gpui_ce_elements::editable_text::{EditableTextState, StringStorage, text_input};

use crate::i18n::tr;
use crate::theme::room;
use crate::theme::{Theme, with_alpha};

mod embedded {
    include!(concat!(env!("OUT_DIR"), "/icons.rs"));
}

/// Serves embedded SVG icons as `icons/<name>.svg`.
pub struct Assets;

impl AssetSource for Assets {
    fn load(&self, path: &str) -> anyhow::Result<Option<Cow<'static, [u8]>>> {
        Ok(embedded::ICONS.iter().find(|(p, _)| *p == path).map(|(_, b)| Cow::Borrowed(*b)))
    }
    fn list(&self, path: &str) -> anyhow::Result<Vec<SharedString>> {
        Ok(embedded::ICONS.iter().filter(|(p, _)| p.starts_with(path)).map(|(p, _)| SharedString::from(*p)).collect())
    }
}

pub fn hsla(c: Rgba) -> Hsla {
    gpui::rgb_to_hsla(c)
}

/// An icon tinted with `color`.
pub fn icon(name: &str, color: Rgba, size: f32) -> impl IntoElement {
    icon_svg(name, color, size)
}

/// [`icon`] as an SVG element, to transform it.
pub fn icon_svg(name: &str, color: Rgba, size: f32) -> gpui::Svg {
    // A desktop icon theme is read straight from its file (gpui's asset registry only
    // serves the embedded icons); anything the theme lacks uses the built-in icon.
    let el = svg().size(px(size)).flex_none().text_color(color);
    match crate::icon_theme::active_path(name) {
        Some(file) => el.external_path(file),
        None => el.path(format!("icons/{name}.svg")),
    }
}

/// Square icon-only button with tooltip text.
pub fn icon_button(name: &'static str, tooltip: &'static str, theme: &Theme) -> Stateful<Div> {
    div_icon_button(name, ElementId::Name(format!("ib-{name}-{tooltip}").into()), theme).tooltip(tooltip_text(tooltip)).on_click(move |_, _, _| log_click(tooltip))
}

/// Every button click in the log, by what the button says (its English label, so the log
/// reads the same in every language).
fn log_click(what: &str) {
    did!("clicked: {what}");
}

/// Redraw `cx`'s view once the frame being drawn is done. For code that runs while
/// drawing (measuring in a `canvas`), where gpui drops a plain `notify`.
pub fn notify_after_draw<V: 'static>(cx: &mut gpui::Context<V>) {
    let view = cx.entity().downgrade();
    cx.defer(move |cx| {
        let _ = view.update(cx, |_, cx| cx.notify());
    });
}

/// Square icon-only button without a tooltip, for self-explanatory icons (− / +).
pub fn bare_icon_button(name: &'static str, id: ElementId, theme: &Theme) -> Stateful<Div> {
    let what = format!("{name} button ({id})");
    div_icon_button(name, id, theme).on_click(move |_, _, _| log_click(&what))
}

fn div_icon_button(name: &'static str, id: ElementId, theme: &Theme) -> Stateful<Div> {
    let hover = theme.surface_hover;
    div()
        .id(id)
        .size(px(32.0))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(theme.radius))
        .cursor_pointer()
        .hover(move |s| s.bg(hover))
        .active(|s| s.opacity(0.8))
        .child(icon(name, theme.text, 18.0))
}

/// Tool-palette toggle button (selected state uses the accent).
pub fn tool_button(name: &'static str, tooltip: &'static str, selected: bool, theme: &Theme) -> Stateful<Div> {
    selectable(icon_button(name, tooltip, theme), selected, theme)
}

/// The look of a toggle button (the accent when it is on).
pub fn selectable(b: Stateful<Div>, selected: bool, theme: &Theme) -> Stateful<Div> {
    if selected { b.bg(theme.selection_bg()).border_1().border_color(with_alpha(theme.accent, 0.7)) } else { b }
}

/// `tip` with the key that does the same, as "Pause (P)". Each pair is made once and
/// kept: tooltips need text that lives on, and there are only a few such pairs.
pub fn with_key(tip: &'static str, key: &'static str) -> &'static str {
    static MADE: std::sync::Mutex<Vec<(&'static str, &'static str, &'static str)>> = std::sync::Mutex::new(Vec::new());
    let Ok(mut made) = MADE.lock() else { return tip };
    if let Some(&(.., s)) = made.iter().find(|(t, k, _)| std::ptr::eq(*t, tip) && *k == key) {
        return s;
    }
    let s: &'static str = Box::leak(format!("{tip} ({key})").into_boxed_str());
    made.push((tip, key, s));
    s
}

pub fn tooltip_text(text: &'static str) -> impl Fn(&mut Window, &mut App) -> gpui::AnyView + 'static {
    move |_, cx| cx.new(|_| Tooltip(text)).into()
}

/// Tooltip with owned text, for long names, paths and URLs shown truncated
/// (wrapped, width-capped).
pub fn text_tooltip(text: impl Into<SharedString>) -> impl Fn(&mut Window, &mut App) -> gpui::AnyView + 'static {
    let text = text.into();
    move |_, cx| cx.new(|_| OwnedTooltip(text.clone())).into()
}

struct OwnedTooltip(SharedString);

impl Render for OwnedTooltip {
    fn render(&mut self, _: &mut Window, cx: &mut gpui::Context<Self>) -> impl IntoElement {
        let t = Theme::get(cx);
        div().max_w(px(520.0)).px_2().py_1().rounded_md().bg(t.bg_alt).border_1().border_color(t.border).text_color(t.text).text_xs().shadow_md().child(soft_wrap(&self.0))
    }
}

struct Tooltip(&'static str);

impl Render for Tooltip {
    fn render(&mut self, _: &mut Window, cx: &mut gpui::Context<Self>) -> impl IntoElement {
        let t = Theme::get(cx);
        div().px_2().py_1().rounded_md().bg(t.bg_alt).border_1().border_color(t.border).text_color(t.text).text_xs().shadow_md().child(self.0)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ButtonKind {
    Primary,
    Normal,
    Danger,
    Ghost,
}

pub fn button(id: impl Into<ElementId>, label: impl Into<SharedString>, kind: ButtonKind, theme: &Theme) -> Stateful<Div> {
    let label = label.into();
    let id: ElementId = id.into();
    let what = if label.is_empty() { format!("{id}") } else { format!("{label} ({id})") };
    let (bg, fg, hover, border) = match kind {
        ButtonKind::Primary => (theme.accent, theme.accent_text, theme.accent_hover, theme.accent),
        ButtonKind::Normal => (theme.surface, theme.text, theme.surface_hover, theme.border),
        ButtonKind::Danger => (theme.surface, theme.danger, theme.surface_hover, theme.border),
        ButtonKind::Ghost => (with_alpha(theme.surface, 0.0), theme.text, theme.surface_hover, with_alpha(theme.border, 0.0)),
    };
    div()
        .id(id)
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .gap_2()
        .h(px(room(32.0, 27.0)))
        .px_3()
        .rounded(px(theme.radius))
        .border_1()
        .border_color(border)
        .bg(bg)
        .text_color(fg)
        .text_sm()
        .cursor_pointer()
        .hover(move |s| s.bg(hover))
        .active(|s| s.opacity(0.85))
        // Empty when the caller adds its own content: no child, or its gap would push that
        // content off center.
        .when(!label.is_empty(), |d| d.child(label))
        .on_click(move |_, _, _| log_click(&what))
}

pub fn icon_text_button(id: impl Into<ElementId>, icon_name: &'static str, label: impl Into<SharedString>, kind: ButtonKind, theme: &Theme) -> Stateful<Div> {
    let color = match kind {
        ButtonKind::Primary => theme.accent_text,
        ButtonKind::Danger => theme.danger,
        _ => theme.text,
    };
    let b = button(id, "", kind, theme);
    b.child(icon(icon_name, color, 16.0)).child(label.into())
}

/// A switch (toggle) bound to a bool.
pub fn switch(id: impl Into<ElementId>, on: bool, theme: &Theme) -> Stateful<Div> {
    div()
        .id(id)
        .flex_none()
        .w(px(36.0))
        .h(px(20.0))
        .cursor_pointer()
        .child(crate::ui::motion::Knob { on, track_on: theme.accent, track_off: theme.border })
}

/// A labelled settings row: label + description on the left, control on the right.
pub fn row(title: impl Into<SharedString>, desc: Option<&str>, control: impl IntoElement, theme: &Theme) -> Div {
    row_with(title.into(), desc, control, theme)
}

/// [`row`] with any element as its label (e.g. text with a word in red).
pub fn row_with(title: impl IntoElement, desc: Option<&str>, control: impl IntoElement, theme: &Theme) -> Div {
    // Wraps on narrow windows: the control drops under its label instead of being clipped.
    div()
        .flex()
        .flex_wrap()
        .items_center()
        .justify_between()
        .gap_x_4()
        .gap_y_2()
        .py(px(room(8.0, 4.0)))
        .child(
            div()
                .flex()
                .flex_col()
                .min_w(px(180.0))
                .flex_1()
                .child(div().text_sm().text_color(theme.text).child(title))
                .children(desc.map(|d| div().text_xs().text_color(theme.text_muted).child(d.to_string()))),
        )
        .child(div().flex().justify_end().min_w_0().max_w_full().child(control))
}

/// The theme's UI font (family and script fallbacks) for a window's root element.
pub trait ThemeFont: Styled + Sized {
    fn theme_font(mut self, theme: &Theme) -> Self {
        let style = self.text_style();
        style.font_family = Some(theme.font_family.clone().into());
        style.font_fallbacks = theme.font_fallbacks.clone();
        self
    }
}

impl<T: Styled> ThemeFont for T {}

/// Full-size column filling a window, with the theme's background, text color and font.
pub fn window_root(theme: &Theme) -> Div {
    div().size_full().flex().flex_col().bg(theme.bg).text_color(theme.text).theme_font(theme).text_size(px(theme.font_size))
}

/// Round, clickable color swatch of `size` px with a 1 px (`thick`: 2 px) `border`.
pub fn color_swatch(id: impl Into<ElementId>, color: Rgba, size: f32, thick: bool, border: Rgba) -> Stateful<Div> {
    let d = div().id(id).size(px(size)).rounded_full().bg(color);
    let d = if thick { d.border_2() } else { d.border_1() };
    d.border_color(border).cursor_pointer()
}

/// Rounded card grouping related rows.
pub fn card(title: Option<&str>, theme: &Theme) -> Div {
    div()
        .flex()
        .flex_col()
        .w_full()
        .p(px(room(16.0, 10.0)))
        .gap(px(room(4.0, 1.0)))
        .rounded(px(theme.radius + 4.0))
        .bg(theme.surface)
        .border_1()
        .border_color(with_alpha(theme.border, 0.6))
        .children(title.map(|t| div().text_sm().font_weight(gpui::FontWeight::SEMIBOLD).text_color(theme.text).pb_1().child(t.to_string())))
}

pub fn heading(text: impl Into<SharedString>, theme: &Theme) -> Div {
    div().text_xl().font_weight(gpui::FontWeight::SEMIBOLD).text_color(theme.text).child(text.into())
}

/// What the search box beside the help `id` looks through, said in its tooltip. Every
/// search box has an entry here (a test checks the ids used in the code).
fn search_scope(id: &str) -> Option<&'static str> {
    Some(match id {
        "history-search-help" | "hw-search-help" => tr("Searches file names, links, text and tags."),
        "archive-search-help" => tr("Searches the names of archived files and of the archives that hold them."),
        "debug-log-search-help" => tr("Searches each message's text, its level and the part of Captare that wrote it."),
        "fx-add-search-help" => tr("Searches effect names, in your language and in English, and what each effect does."),
        "settings-search-help" | "ts-search-help" => tr("Searches setting names, their sections and the choices they offer."),
        _ => return None,
    })
}

/// The example text in every search box: `what` it searches, and that patterns work too.
/// [`search_help`] beside the box has the details.
pub fn search_hint(what: &str) -> SharedString {
    trf!("{search} - also *wildcards* and /regex/", search = what).into()
}

/// Beside every search box: what it searches and what can be typed there, or what is
/// wrong with the pattern.
pub fn search_help(id: &'static str, typed: &str, theme: &Theme) -> Stateful<Div> {
    let problem = search_problem(typed);
    let color = if problem.is_some() { theme.danger } else { theme.text_muted };
    let text = problem.unwrap_or_else(|| {
        let scope = search_scope(id);
        debug_assert!(scope.is_some(), "no description for the search box {id}");
        [
            scope.unwrap_or(""),
            "",
            tr("Type any text, or use a pattern:"),
            "",
            tr("*.png - wildcards: * is any text, ? is one character"),
            tr("[a-f]* - one of these characters; [!a-f]: none of them"),
            tr("*.{png,jpg} - one of several"),
            tr("/^shot_[0-9]+/ - a regular expression between slashes"),
        ]
        .join("\n")
    });
    div().id(id).flex_none().size(px(24.0)).flex().items_center().justify_center().child(icon("info", color, 16.0)).tooltip(text_tooltip(text))
}

/// Why a search finds nothing: a mistake in its pattern.
pub fn search_problem(typed: &str) -> Option<String> {
    captare_core::search::Search::new(typed).problem().map(|e| trf!("The pattern has a mistake: {error}", error = e))
}

pub fn muted(text: impl Into<SharedString>, theme: &Theme) -> Div {
    div().text_sm().text_color(theme.text_muted).child(text.into())
}

/// Segmented control: one of several options.
pub fn segmented<T: Clone + PartialEq + 'static>(id: &str, options: &[(T, &'static str)], selected: &T, on_select: impl Fn(T, &mut App) + 'static + Clone, theme: &Theme) -> Div {
    let mut d = div().flex().flex_wrap().max_w_full().p(px(2.0)).gap(px(2.0)).rounded(px(theme.radius)).bg(theme.bg_alt).border_1().border_color(theme.border);
    for (i, (val, label)) in options.iter().enumerate() {
        let sel = val == selected;
        let v = val.clone();
        let f = on_select.clone();
        let hover = theme.surface_hover;
        d = d.child(
            div()
                .id(ElementId::Name(format!("{id}-{i}").into()))
                .px_3()
                .py(px(room(4.0, 2.0)))
                .rounded(px(theme.radius - 2.0))
                .text_sm()
                .cursor_pointer()
                .when(sel, |e| e.bg(theme.accent).text_color(theme.accent_text))
                .when(!sel, |e| e.text_color(theme.text).hover(move |s| s.bg(hover)))
                .on_click(move |_, _, cx| f(v.clone(), cx))
                .child(*label),
        );
    }
    d
}

/// `−  value  +` control. `on_step` receives the direction (−1 or +1) and whether Shift
/// was held. `compact` uses smaller buttons. No tooltips: − and + speak for themselves.
pub fn stepper<V: 'static>(
    id: &str,
    shown: impl Into<SharedString>,
    value_width: f32,
    compact: bool,
    theme: &Theme,
    cx: &mut gpui::Context<V>,
    on_step: impl Fn(&mut V, i64, bool, &mut gpui::Context<V>) + Clone + 'static,
) -> Div {
    let button = |name: &'static str, suffix: &str| {
        let b = bare_icon_button(name, ElementId::Name(format!("{id}-{suffix}").into()), theme);
        if compact { b.size(px(24.0)) } else { b }
    };
    let dec = on_step.clone();
    // At least `value_width`: longer values (other languages, larger fonts) widen the box.
    // Full-size steppers share one width so a column of them lines up.
    let value_width = if compact { value_width } else { value_width.max(72.0) };
    let value = div().min_w(px(value_width)).text_center().text_sm().whitespace_nowrap().child(shown.into());
    // A rounded, darker box like the segmented controls, so steppers match them.
    div()
        .flex()
        .flex_none()
        .items_center()
        .p(px(2.0))
        .rounded(px(theme.radius))
        .bg(theme.bg_alt)
        .border_1()
        .border_color(theme.border)
        .when(compact, |d| d.gap_0p5())
        .when(!compact, |d| d.gap_1())
        .child(button("minus", "dec").on_click(cx.listener(move |v, ev: &gpui::ClickEvent, _, cx| dec(v, -1, ev.modifiers().shift, cx))))
        .child(value)
        .child(button("plus", "inc").on_click(cx.listener(move |v, ev: &gpui::ClickEvent, _, cx| on_step(v, 1, ev.modifiers().shift, cx))))
}

/// Single-line text field. State is keyed by `key` and lives as long as it is rendered.
pub fn text_field(key: ElementId, initial: String, placeholder: &'static str, window: &mut Window, cx: &mut App) -> (gpui::Entity<EditableTextState>, impl IntoElement + use<>) {
    let state = EditableTextState::use_keyed_init(key.clone(), window, cx, move |_, _| StringStorage::from(initial));
    let el = field_of(key, &state, placeholder.into(), 0.0, cx);
    (state, el)
}

/// The field that edits `state`, with `trail` pixels left free at its end.
fn field_of(key: ElementId, state: &gpui::Entity<EditableTextState>, placeholder: SharedString, trail: f32, cx: &App) -> impl IntoElement + use<> {
    let t = Theme::get(cx);
    let edges_key = ElementId::NamedChild(std::sync::Arc::new(key.clone()), "edges".into());
    let el = text_input(key)
        .state(state.downgrade())
        .placeholder(placeholder)
        .placeholder_color(t.text_muted)
        .caret_color(hsla(t.accent))
        .caret_blink_interval_500ms()
        .w_full()
        .min_h_auto()
        .max_h_auto()
        .whitespace_nowrap()
        // Long text scrolls inside the field instead of running past it.
        .min_w_0()
        .overflow_x_scroll()
        .pl_3()
        .pr(px(12.0 + trail))
        .py(px(6.0))
        .rounded(px(t.radius))
        .border_1()
        .border_color(t.border)
        .bg(t.surface)
        .text_sm()
        .text_color(t.text);
    SoftEdges { trail, ..soft_edges(edges_key, state, el, t.surface) }
}

/// The field of every search box, for a `state` kept elsewhere: what is typed, and at its
/// right end a button that erases it.
pub fn search_input(key: impl Into<ElementId>, state: &gpui::Entity<EditableTextState>, what: &str, cx: &App) -> Div {
    /// Room for the button.
    const ERASE: f32 = 24.0;
    let key = key.into();
    let erase_key = ElementId::NamedChild(std::sync::Arc::new(key.clone()), "erase".into());
    let typed = !state.read(cx).as_str().is_empty();
    let t = Theme::get(cx);
    let erase = typed.then(|| {
        let state = state.clone();
        bare_icon_button("close", erase_key, t).size(px(ERASE)).tooltip(tooltip_text(tr("Clear"))).occlude().on_click(move |_, window, cx| {
            state.update(cx, |s, cx| s.emplace("", cx));
            // Ready for the next search.
            gpui::Focusable::focus_handle(state.read(cx), cx).focus(window, cx);
        })
    });
    div()
        .relative()
        .w_full()
        .min_w_0()
        .child(field_of(key, state, search_hint(what), if typed { ERASE } else { 0.0 }, cx))
        .children(erase.map(|b| div().absolute().top_0().bottom_0().right(px(5.0)).flex().items_center().child(b)))
}

/// A search box for `what` ("Search settings"): [`text_field`] where Escape clears the text. With nothing typed, Escape goes
/// on to the window, which takes the focus back from the field.
pub fn search_field(key: ElementId, initial: String, what: &str, window: &mut Window, cx: &mut App) -> (gpui::Entity<EditableTextState>, gpui::Div) {
    let state = EditableTextState::use_keyed_init(key.clone(), window, cx, move |_, _| StringStorage::from(initial));
    let s = state.clone();
    let el = search_input(key, &state, what, cx).on_key_down(move |ev: &gpui::KeyDownEvent, _, cx| {
        if clear_on_escape(&s, ev, cx) {
            cx.stop_propagation();
        }
    });
    (state, el)
}

/// Escape in a search box with text in it: clear the text. `true` when it did.
pub fn clear_on_escape(search: &gpui::Entity<EditableTextState>, ev: &gpui::KeyDownEvent, cx: &mut App) -> bool {
    let m = &ev.keystroke.modifiers;
    if ev.keystroke.key != "escape" || m.control || m.alt || m.shift || m.platform || search.read(cx).as_str().is_empty() {
        return false;
    }
    search.update(cx, |s, cx| s.emplace("", cx));
    true
}

/// A single-line input whose text fades out at a side where it goes on, rather than
/// stopping dead at the border as if it were cut off. `input` edits `state`.
pub fn soft_edges<E: StatefulInteractiveElement + IntoElement + 'static>(key: impl Into<ElementId>, state: &gpui::Entity<EditableTextState>, input: E, bg: Rgba) -> SoftEdges<E> {
    SoftEdges { key: key.into(), state: state.clone(), input, bg, trail: 0.0 }
}

#[derive(IntoElement)]
pub struct SoftEdges<E: StatefulInteractiveElement + IntoElement + 'static> {
    key: ElementId,
    state: gpui::Entity<EditableTextState>,
    input: E,
    bg: Rgba,
    /// Kept free of text at the right end.
    trail: f32,
}

impl<E: StatefulInteractiveElement + IntoElement + 'static> RenderOnce for SoftEdges<E> {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let caret_key = ElementId::NamedChild(std::sync::Arc::new(self.key.clone()), "caret".into());
        let handle = window.use_keyed_state(self.key, cx, |_, _| gpui::ScrollHandle::new()).read(cx).clone();
        let caret = window.use_keyed_state(caret_key, cx, |_, _| None);
        let (bg, trail, state) = (self.bg, self.trail, self.state);
        let input = self.input.track_scroll(&handle);
        let scroll = handle.clone();
        div().relative().w_full().min_w_0().child(input).child(
            gpui::canvas(
                move |_, window, cx| keep_caret_in_view(&state, &caret, &scroll, trail, window, cx),
                move |_, _, window, _| {
                    const FADE: f32 = 26.0;
                    // Solid over the field's padding, inside its border.
                    const SOLID: f32 = 9.0;
                    let b = handle.bounds();
                    if f32::from(b.size.width) < 4.0 * FADE {
                        return;
                    }
                    let before = -f32::from(handle.offset().x);
                    let after = f32::from(handle.max_offset().x) - before;
                    let (top, h) = (b.top() + px(2.0), b.size.height - px(4.0));
                    let mut side = |solid_x: gpui::Pixels, solid: f32, fade_x: gpui::Pixels, angle: f32| {
                        let at = |x, w: f32| gpui::Bounds::new(gpui::point(x, top), gpui::size(px(w), h));
                        window.paint_quad(fill(at(solid_x, solid), bg));
                        window.paint_quad(fill(at(fade_x, FADE), gpui::linear_gradient(angle, gpui::linear_color_stop(with_alpha(bg, 0.0), 0.0), gpui::linear_color_stop(bg, 1.0))));
                    };
                    if after > 1.0 {
                        let x = b.right() - px(1.0 + SOLID + trail);
                        side(x, SOLID + trail, x - px(FADE), 90.0);
                    }
                    if before > 1.0 {
                        let x = b.left() + px(1.0);
                        side(x, SOLID, x + px(SOLID), 270.0);
                    }
                },
            )
            .absolute()
            .top_0()
            .left_0()
            .size_full(),
        )
    }
}

/// Scroll a single-line field to its caret when that moved out of sight. The field does so
/// itself only while nothing tracks its scroll position, which the soft edges need.
fn keep_caret_in_view(state: &gpui::Entity<EditableTextState>, last: &gpui::Entity<Option<(u16, usize)>>, scroll: &gpui::ScrollHandle, trail: f32, window: &mut Window, cx: &mut App) {
    use gpui::EntityInputHandler as _;
    let focused = gpui::Focusable::focus_handle(state.read(cx), cx).is_focused(window);
    let found = state.update(cx, |s, cx| {
        let sel = s.selected_text_range(true, window, cx)?;
        let at = if sel.reversed { sel.range.start } else { sel.range.end };
        Some(((s.version(), at), s.bounds_for_range(at..at, gpui::Bounds::default(), window, cx)?.left()))
    });
    let Some((now, x)) = found else { return };
    let moved = last.update(cx, |l, _| l.replace(now) != Some(now));
    // Only after typing or moving it: the mouse wheel may leave it out of sight.
    if !moved || !focused {
        return;
    }
    // Between the paddings, inside the border.
    let width = f32::from(scroll.bounds().size.width) - 26.0 - trail;
    let by = caret_scroll(f32::from(x), width);
    if by != 0.0 {
        let o = scroll.offset();
        scroll.set_offset(gpui::point((o.x - px(by)).min(px(0.0)), o.y));
        let state = state.clone();
        cx.defer(move |cx| state.update(cx, |_, cx| cx.notify()));
    }
}

/// How far to scroll so a caret at `x` of the `width` in sight shows (0: it does).
fn caret_scroll(x: f32, width: f32) -> f32 {
    /// The caret's own width.
    const CARET: f32 = 2.0;
    if x < 0.0 {
        x
    } else if x + CARET > width {
        x + CARET - width
    } else {
        0.0
    }
}

/// A [`text_field`] showing `current`; returns the edited text when it differs from
/// `current`, so callers can write it back.
///
/// The field also follows `current` when it changes elsewhere (a preset button, Reload
/// Config, an import, `captare config set`): only text the user typed is reported, so an
/// outside change is never overwritten by the field's stale text.
pub fn edited_text_field(key: ElementId, current: &str, placeholder: SharedString, window: &mut Window, cx: &mut App) -> (Option<String>, impl IntoElement + use<>) {
    let initial = current.to_string();
    let state = EditableTextState::use_keyed_init(key.clone(), window, cx, move |_, _| StringStorage::from(initial));
    let edited = follow(&key, &state, current, window, cx);
    (edited, field_of(key, &state, placeholder, 0.0, cx))
}

/// [`search_field`] that works like [`edited_text_field`].
pub fn edited_search_field(key: ElementId, current: &str, what: &str, window: &mut Window, cx: &mut App) -> (Option<String>, Div) {
    let (state, el) = search_field(key.clone(), current.to_string(), what, window, cx);
    (follow(&key, &state, current, window, cx), el)
}

pub fn follow_field(key: &ElementId, state: &gpui::Entity<EditableTextState>, current: &str, window: &mut Window, cx: &mut App) -> Option<String> {
    follow(key, state, current, window, cx)
}

/// What was typed into the field `key`, when it differs from `current`; a `current` that
/// changed elsewhere goes into the field.
fn follow(key: &ElementId, state: &gpui::Entity<EditableTextState>, current: &str, window: &mut Window, cx: &mut App) -> Option<String> {
    let sync_key = ElementId::NamedChild(std::sync::Arc::new(key.clone()), "sync".into());
    let version = state.read(cx).version();
    let initial = current.to_string();
    let sync = window.use_keyed_state(sync_key, cx, move |_, _| FieldSync { version, value: initial, wrote: false });
    let now = state.read(cx).as_str().to_string();
    let (decision, next) = sync.read(cx).step(version, &now, current);
    let edited = match decision {
        FieldSync::EDITED => Some(now),
        FieldSync::EXTERNAL => {
            let cur = current.to_string();
            state.update(cx, |s, cx| s.emplace(&cur, cx));
            None
        }
        _ => None,
    };
    // After `emplace` the field's version moved on: remember it so it isn't taken for typing.
    let version = state.read(cx).version();
    sync.update(cx, |s, _| *s = FieldSync { version, ..next });
    edited
}

/// What [`edited_text_field`] last saw: the field's text version and the outside value.
#[derive(Debug, Clone, PartialEq)]
struct FieldSync {
    version: u16,
    value: String,
    /// An edit was reported last frame: the next change of the outside value is its echo
    /// (possibly normalised, e.g. trimmed), not an outside change.
    wrote: bool,
}

impl FieldSync {
    const NONE: u8 = 0;
    const EDITED: u8 = 1;
    const EXTERNAL: u8 = 2;

    /// Decide for one frame: the user typed (`EDITED`), the value changed elsewhere
    /// (`EXTERNAL`: load it into the field) or nothing to do. Returns the next state.
    fn step(&self, version: u16, now: &str, current: &str) -> (u8, FieldSync) {
        let typed = version != self.version;
        if typed {
            let d = if now != current { Self::EDITED } else { Self::NONE };
            return (d, FieldSync { version, value: current.to_string(), wrote: d == Self::EDITED });
        }
        if current != self.value && !self.wrote && now != current {
            return (Self::EXTERNAL, FieldSync { version, value: current.to_string(), wrote: false });
        }
        (Self::NONE, FieldSync { version, value: current.to_string(), wrote: false })
    }
}

/// A small rounded label in `color`.
pub fn badge(text: impl Into<SharedString>, color: Rgba) -> Div {
    div().px_2().py(px(1.0)).rounded_full().text_xs().bg(with_alpha(color, 0.16)).text_color(color).child(text.into())
}

/// Format a byte count.
pub fn human_size(n: u64) -> String {
    const U: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut v = n as f64;
    let mut i = 0;
    // 1023.96 KiB shows as "1.0 MiB", not as "1024.0 KiB".
    while v >= 1023.95 && i < U.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 { format!("{n} B") } else { format!("{v:.1} {}", U[i]) }
}

/// Filled quad (builder-based replacement for gpui's deprecated `fill`).
pub fn fill(bounds: impl Into<gpui::Bounds<gpui::Pixels>>, background: impl Into<gpui::Background>) -> gpui::PaintQuad {
    gpui::PaintQuad::new(bounds).background(background)
}

/// 1 px outlined quad (replacement for gpui's deprecated `outline`).
pub fn outline(bounds: impl Into<gpui::Bounds<gpui::Pixels>>, color: impl Into<gpui::Background>, style: gpui::BorderStyle) -> gpui::PaintQuad {
    gpui::PaintQuad::new(bounds).border_widths(1f32).border_color(color).border_style(style)
}

/// Human-readable name for a capture or shortcut backend id.
pub fn pretty_backend(id: &str) -> String {
    match id {
        "kwin" => "KWin".into(),
        "portal" => "XDG Desktop Portal".into(),
        "kglobalaccel" => "KDE Plasma Global Shortcuts".into(),
        "x11" => "X11".into(),
        "wlr-screencopy" => "wlroots".into(),
        "ext-image-copy" => "ext-image-copy-capture".into(),
        "gnome" => "GNOME Shell".into(),
        "coregraphics" => "Core Graphics".into(),
        "gdi" => "Windows GDI".into(),
        "win32" => "Windows".into(),
        "carbon" => "macOS".into(),
        "macos" => "macOS".into(),
        "linux" => "Linux".into(),
        "none" => tr("None").into(),
        other => {
            let mut c = other.chars();
            c.next().map(|f| f.to_uppercase().collect::<String>() + c.as_str()).unwrap_or_default()
        }
    }
}

/// Display copy of `s` with zero-width break opportunities inside long unbroken runs
/// (URLs, paths, tokens): gpui wraps only between words, so such a run would otherwise
/// run past its box.
pub fn soft_wrap(s: &str) -> String {
    const RUN: usize = 24;
    let mut out = String::with_capacity(s.len() + s.len() / RUN * 3);
    let mut run = 0;
    for c in s.chars() {
        out.push(c);
        if c.is_whitespace() {
            run = 0;
        } else {
            run += 1;
            if run >= RUN || (run >= 8 && matches!(c, '/' | '\\' | '?' | '&' | '=' | '.' | ',' | '"')) {
                out.push('\u{200b}');
                run = 0;
            }
        }
    }
    out
}


/// What a thumbnail's badge says about the file called `name`: its type, as "PNG" or "MP4".
/// `None` for names without a usual extension (links, "notes", "archive.2026-12-19 backup").
pub fn file_type(name: &str) -> Option<String> {
    let (stem, ext) = name.rsplit_once('.')?;
    let usual = !stem.is_empty() && !name.contains(['/', '\\']) && ((1..=5).contains(&ext.len()) || ["webloc", "desktop"].iter().any(|k| ext.eq_ignore_ascii_case(k))) && ext.bytes().all(|b| b.is_ascii_alphanumeric()) && ext.bytes().any(|b| b.is_ascii_alphabetic());
    usual.then(|| ext.to_ascii_uppercase())
}

/// The file type in the bottom-right corner of a thumbnail, as a faint watermark: light
/// letters with a soft dark edge, so they show on any picture without standing out. `None`
/// when turned off in Settings. The thumbnail's box must be `relative`.
pub fn type_badge(name: &str, small: bool, cx: &App) -> Option<Div> {
    if !crate::state::AppState::config(cx).history.show_file_type {
        return None;
    }
    let label = gpui::SharedString::from(file_type(name)?);
    let (inset, font) = if small { (3.0, 9.0) } else { (6.0, 12.0) };
    let letters = |offset: f32, color: u32, alpha: f32| {
        div().absolute().bottom(px(inset - offset)).right(px(inset - offset)).text_color(with_alpha(gpui::rgb(color), alpha)).child(label.clone())
    };
    Some(
        div()
            .absolute()
            .inset_0()
            .text_size(px(font))
            .line_height(px(font + 2.0))
            .font_weight(gpui::FontWeight::SEMIBOLD)
            .child(letters(1.0, 0x000000, 0.7))
            .child(letters(0.0, 0xffffff, 0.6)),
    )
}

#[cfg(test)]
mod tests {
    /// Every search box says what it searches: each `search_help` id in the sources has a
    /// description.
    #[test]
    fn file_types_for_badges() {
        use super::file_type;
        for (name, want) in [
            ("captare_2026-12-19.png", Some("PNG")),
            ("clip.final.Mp4", Some("MP4")),
            ("a.jpeg", Some("JPEG")),
            ("backup.7z", Some("7Z")),
            ("notes", None),
            (".bashrc", None),
            ("v1.2", None),
            ("a.b c", None),
            ("https://example.com/a.png", None),
            ("a.verylong", None),
            ("example.com_x.webloc", Some("WEBLOC")),
            ("example.com_x.desktop", Some("DESKTOP")),
            ("a.", None),
        ] {
            assert_eq!(file_type(name).as_deref(), want, "{name}");
        }
    }

    #[test]
    fn every_search_box_says_what_it_searches() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut ids = Vec::new();
        let mut stack = vec![root];
        while let Some(dir) = stack.pop() {
            for e in std::fs::read_dir(&dir).unwrap().flatten() {
                let p = e.path();
                if p.is_dir() {
                    stack.push(p);
                } else if p.extension().is_some_and(|x| x == "rs") {
                    let src = std::fs::read_to_string(&p).unwrap();
                    for part in src.split("search_help(\"").skip(1) {
                        ids.push(part.split('"').next().unwrap().to_string());
                    }
                }
            }
        }
        assert!(ids.len() >= 6, "found only {ids:?}");
        for id in ids {
            assert!(super::search_scope(&id).is_some(), "the search box {id} doesn't say what it searches");
        }
    }

    #[test]
    fn a_field_scrolls_only_as_far_as_its_caret_needs() {
        assert_eq!(super::caret_scroll(0.0, 100.0), 0.0);
        assert_eq!(super::caret_scroll(98.0, 100.0), 0.0);
        assert_eq!(super::caret_scroll(130.0, 100.0), 32.0);
        assert_eq!(super::caret_scroll(-15.0, 100.0), -15.0);
    }

    #[test]
    fn soft_wrap_breaks_long_runs_only() {
        assert_eq!(super::soft_wrap("short words stay"), "short words stay");
        let w = super::soft_wrap(&"x".repeat(60));
        assert_eq!(w.replace('\u{200b}', ""), "x".repeat(60));
        assert!(w.split('\u{200b}').all(|p| p.chars().count() <= 24));
    }

    #[test]
    fn sizes_never_show_1024_of_a_unit() {
        use super::human_size;
        assert_eq!(human_size(0), "0 B");
        assert_eq!(human_size(1023), "1023 B");
        assert_eq!(human_size(1024), "1.0 KiB");
        assert_eq!(human_size(1536), "1.5 KiB");
        assert_eq!(human_size(1024 * 1024 - 1), "1.0 MiB");
        assert_eq!(human_size(1024 * 1024 - 60), "1023.9 KiB");
        assert_eq!(human_size(u64::MAX), "16777216.0 TiB");
    }

    use super::FieldSync;

    fn st(version: u16, value: &str) -> FieldSync {
        FieldSync { version, value: value.into(), wrote: false }
    }

    #[test]
    fn typing_is_reported_and_its_echo_is_not_an_outside_change() {
        // The user types a trailing space; the setter trims it.
        let (d, next) = st(1, "http://x").step(2, "http://x ", "http://x");
        assert_eq!(d, FieldSync::EDITED);
        // The setter trimmed it back to the same value: the field keeps its text.
        let (d, next) = next.step(2, "http://x ", "http://x");
        assert_eq!(d, FieldSync::NONE);
        assert!(!next.wrote);
        let (d, next) = st(1, "a").step(2, "ab ", "a");
        assert_eq!(d, FieldSync::EDITED);
        // Next frame: the config holds the trimmed "ab"; the field keeps "ab ".
        let (d, next) = next.step(2, "ab ", "ab");
        assert_eq!(d, FieldSync::NONE);
        // And later frames leave it alone too.
        assert_eq!(next.step(2, "ab ", "ab").0, FieldSync::NONE);
    }

    #[test]
    fn outside_changes_are_loaded_into_the_field() {
        // A preset button changed the value; the field still shows the old text.
        let (d, next) = st(3, "$hex").step(3, "$hex", "$r, $g, $b");
        assert_eq!(d, FieldSync::EXTERNAL);
        assert_eq!(next.value, "$r, $g, $b");
        // Unchanged afterwards: nothing to do.
        assert_eq!(next.step(3, "$r, $g, $b", "$r, $g, $b").0, FieldSync::NONE);
    }
}
