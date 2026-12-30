//! Image Effects window: build an effect preset with a live preview (ShareX's
//! "Image Effects" dialog). Every effect parameter gets a proper control, and every
//! change is saved to the preset right away.
//!
//! Also the preset list operations of the Image Effects page (rename, duplicate,
//! delete, reorder, import and export), which keep references to a preset in sync.

use gpui::AppContext as _;
use std::path::PathBuf;
use std::sync::Arc;

use captare_core::effects::{ANCHORS, EffectPreset, EffectStep, Gradient, ImageEffect, ParamInfo, ParamKind, Rgba as CRgba};
use captare_core::Config;
use gpui::{App, Bounds, Context, ElementId, Global, RenderImage, Window, WindowHandle, canvas, div, prelude::*, px, size};
use image::RgbaImage;
use serde_json::{Value, json};

use crate::i18n::{n_, tr};
use crate::state::AppState;
use crate::theme::{Theme, from_core, with_alpha};
use crate::ui::motion;
use crate::ui::widgets::*;

pub struct EffectsView {
    /// The preview image and its label; `None` shows the built-in sample.
    image: Option<(Arc<RgbaImage>, String)>,
    /// Opened on an image from Tools → Image Effects: "Apply" processes it.
    apply_to_image: bool,
    preset: EffectPreset,
    preview: Option<Arc<RenderImage>>,
    /// Replaced previews, released on the next frame.
    stale: crate::ui::tools_more::Stale,
    generation: u64,
    rendering: bool,
    /// A render runs in the background; changes meanwhile start the next one when it ends.
    in_flight: bool,
    adding: bool,
    /// The effect list: what was typed in its search box, and the category shown (`None`: all).
    add_query: String,
    add_category: Option<&'static str>,
    selected: Option<usize>,
    save_pending: bool,
    /// Changes stay here and never reach the saved preset: it was deleted on the Image
    /// Effects page while this window works on an image, or the window was opened from the
    /// editor, where the preset is only a starting point for a scratch copy.
    deleted: bool,
    /// The last error (opening a preview image, saving), shown over the preview.
    error: Option<String>,
    /// Text fields: the value each one last showed, to tell outside changes from typing.
    synced: std::collections::HashMap<String, String>,
    /// Opened from the editor: "Apply" hands the result back instead of running the
    /// after-capture tasks.
    on_apply: Option<ApplyFn>,
}

/// Receives the processed image when "Apply" is clicked.
pub type ApplyFn = std::rc::Rc<dyn Fn(RgbaImage, &mut App)>;

/// Open editor windows, so a preset is edited in one window at a time and renames or
/// deletions on the Image Effects page reach them.
struct EffectWindows(Vec<WindowHandle<EffectsView>>);
impl Global for EffectWindows {}

/// Largest preview picture. Effects always run on the full-size image (sizes in effect
/// settings are pixels, so the preview matches the saved file); only the result is
/// reduced for display.
const PREVIEW_MAX: (u32, u32) = (2560, 1600);

const SWATCHES: &[u32] = &[0x000000, 0xffffff, 0xef4444, 0xf97316, 0xeab308, 0x22c55e, 0x3b82f6, 0x8b5cf6, 0xec4899, 0x6b7280];

fn sample() -> RgbaImage {
    // A neutral sample "window" so presets can be edited without a screenshot.
    let mut img = RgbaImage::from_pixel(640, 400, image::Rgba([246, 247, 249, 255]));
    for y in 0..36 {
        for x in 0..640 {
            img.put_pixel(x, y, image::Rgba([228, 231, 235, 255]));
        }
    }
    for (i, w) in [420u32, 360, 500, 300, 460].iter().enumerate() {
        let y0 = 70 + i as u32 * 48;
        for y in y0..y0 + 14 {
            for x in 40..40 + w {
                img.put_pixel(x, y, image::Rgba([120, 130, 145, 255]));
            }
        }
    }
    img
}

/// The rendered result, reduced to fit [`PREVIEW_MAX`] when larger.
fn preview_of(out: RgbaImage) -> RgbaImage {
    if out.width() > PREVIEW_MAX.0 || out.height() > PREVIEW_MAX.1 { captare_image::encode::thumbnail(&out, PREVIEW_MAX.0, PREVIEW_MAX.1) } else { out }
}

/// A parameter value for its text field: integers plainly, floats without trailing zeros.
fn fmt_number(v: f64, int: bool) -> String {
    if int {
        return format!("{}", v.round() as i64);
    }
    let s = format!("{v:.3}");
    let s = s.trim_end_matches('0').trim_end_matches('.');
    if s == "-0" { "0".to_string() } else { s.to_string() }
}

/// What the text typed in a number field with limits `min`..`max` sets: the value, and
/// whether the field's text is replaced by it. `editing`: the field still has the focus, so
/// text that isn't a value in range yet (a first digit, a lone "-") is left to finish.
fn typed_number(text: &str, (min, max): (f64, f64), int: bool, editing: bool) -> Option<(f64, bool)> {
    match text.trim().parse::<f64>().ok().filter(|x| x.is_finite()) {
        Some(x) => {
            let x = if int { x.round() } else { x };
            let clamped = x.clamp(min, max);
            if clamped == x {
                Some((x, false))
            } else {
                (!editing).then_some((clamped, true))
            }
        }
        // Not a number: once done typing, the field shows the value it has.
        None => (!editing).then_some((f64::NAN, true)),
    }
}

/// "keep_aspect" → "Keep Aspect", translated. Choice values are `&'static` and few, so
/// each English label is built (and leaked) once.
fn choice_label(value: &'static str) -> &'static str {
    static CACHE: std::sync::Mutex<Vec<(&'static str, &'static str)>> = std::sync::Mutex::new(Vec::new());
    let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    let english = match cache.iter().find(|(v, _)| *v == value) {
        Some((_, l)) => *l,
        None => {
            let l: &'static str = Box::leak(pretty(value).into_boxed_str());
            cache.push((value, l));
            l
        }
    };
    tr(english)
}

/// "keep_aspect" → "Keep Aspect".
pub(crate) fn pretty(s: &str) -> String {
    s.split('_')
        .filter(|w| !w.is_empty())
        .map(|w| match w {
            "of" => w.to_string(),
            "dont" => "Don't".to_string(),
            _ => {
                let mut c = w.chars();
                c.next().map(|f| f.to_uppercase().collect::<String>() + c.as_str()).unwrap_or_default()
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn gradient_presets() -> Vec<(&'static str, Gradient)> {
    let g = |a: u32, b: u32| Gradient {
        stops: vec![(0.0, CRgba([(a >> 16) as u8, (a >> 8) as u8, a as u8, 255])), (1.0, CRgba([(b >> 16) as u8, (b >> 8) as u8, b as u8, 255]))],
        angle: 135.0,
    };
    vec![
        (n_("Indigo"), g(0x6366f1, 0xec4899)),
        (n_("Ocean"), g(0x06b6d4, 0x3b82f6)),
        (n_("Sunset"), g(0xf97316, 0xef4444)),
        (n_("Forest"), g(0x22c55e, 0x14532d)),
        (n_("Night"), g(0x1e293b, 0x0f172a)),
        (n_("Peach"), g(0xfecaca, 0xfde68a)),
    ]
}

impl EffectsView {
    fn rerender(&mut self, cx: &mut Context<Self>) {
        self.generation += 1;
        self.rendering = true;
        // One full-size render at a time: quick edits don't pile up renders.
        if !self.in_flight {
            self.start_render(cx);
        }
    }

    fn start_render(&mut self, cx: &mut Context<Self>) {
        self.in_flight = true;
        let generation = self.generation;
        let src = self.image.as_ref().map(|(i, _)| i.clone());
        let effects = self.preset.active();
        cx.spawn(async move |this, cx| {
            let img = cx
                .background_spawn(async move {
                    let src = match src {
                        Some(i) => (*i).clone(),
                        None => sample(),
                    };
                    crate::images::into_render(preview_of(captare_image::effects::apply(src, &effects)))
                })
                .await;
            let _ = this.update(cx, |v, cx| {
                v.in_flight = false;
                if v.generation == generation {
                    let old = v.preview.replace(img);
                    v.stale.push(old);
                    v.rendering = false;
                    cx.notify();
                } else {
                    // Settings changed while it ran: render the latest ones.
                    v.start_render(cx);
                }
            });
        })
        .detach();
    }

    /// The effect list changed: update the preview and save the preset.
    fn changed(&mut self, cx: &mut Context<Self>) {
        self.rerender(cx);
        self.persist(cx);
        cx.notify();
    }

    /// Write the preset into the config now and to disk shortly after (edits can come
    /// in quick succession, e.g. typing a colour).
    fn persist(&mut self, cx: &mut Context<Self>) {
        if self.deleted {
            return;
        }
        let p = self.preset.clone();
        let changed = p.clone();
        cx.defer(move |cx| preset_edited(&changed, cx));
        let c = &mut AppState::get_mut(cx).config;
        match c.effect_presets.iter_mut().find(|x| x.name == p.name) {
            Some(x) => x.effects = p.effects,
            None => c.effect_presets.push(p),
        }
        if self.save_pending {
            return;
        }
        self.save_pending = true;
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(std::time::Duration::from_millis(400)).await;
            // Also when the window was closed meanwhile.
            cx.update(|cx| {
                let saved = AppState::config(cx).save().inspect_err(|e| log::error!("saving config: {e}"));
                let _ = this.update(cx, |v, _| {
                    v.save_pending = false;
                    if let Err(e) = saved {
                        v.error = Some(trf!("Cannot save the preset: {error}", error = e));
                    }
                });
                cx.refresh_windows();
            });
        })
        .detach();
    }

    fn set(&mut self, i: usize, key: &str, value: Value, cx: &mut Context<Self>) {
        if let Some(e) = self.preset.effects.get_mut(i)
            && e.effect.set_param(key, value)
        {
            self.changed(cx);
        }
        cx.notify();
    }

    /// Preview on an image file instead of the sample.
    fn load_preview(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            let img = cx.background_spawn(async move { captare_image::encode::open(&path) }).await;
            let _ = this.update(cx, |v, cx| match img {
                Ok(img) => {
                    v.error = None;
                    v.image = Some((Arc::new(img), name));
                    v.rerender(cx);
                }
                Err(e) => {
                    crate::trail::error("image effects: cannot open the preview image", &e);
                    v.error = Some(trf!("Cannot open {name}: {error}", name, error = format!("{e:#}")));
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// A text field showing `cur` that follows changes made elsewhere (swatches,
    /// Browse…, another effect taking this row after a reorder) and returns what the
    /// user typed when it differs from `cur`.
    fn synced_field(&mut self, id: String, cur: &str, placeholder: &'static str, window: &mut Window, cx: &mut Context<Self>) -> (Option<String>, gpui::AnyElement) {
        let (typed, el, _) = self.synced_field_focus(id, cur, placeholder, window, cx);
        (typed, el)
    }

    /// [`Self::synced_field`], also telling whether the field has the keyboard focus.
    fn synced_field_focus(&mut self, id: String, cur: &str, placeholder: &'static str, window: &mut Window, cx: &mut Context<Self>) -> (Option<String>, gpui::AnyElement, bool) {
        let (state, el) = text_field(ElementId::Name(id.clone().into()), cur.to_string(), placeholder, window, cx);
        let typed = state.read(cx).as_str().to_string();
        let focused = gpui::Focusable::focus_handle(state.read(cx), cx).is_focused(window);
        if self.synced.get(&id).map(String::as_str) != Some(cur) {
            self.synced.insert(id, cur.to_string());
            if typed != cur {
                let cur = cur.to_string();
                state.update(cx, |s, cx| s.emplace(&cur, cx));
            }
            return (None, el.into_any_element(), focused);
        }
        ((typed != cur).then_some(typed), el.into_any_element(), focused)
    }

    /// Apply a value typed into field `id` (after this frame), remembering its
    /// canonical text so the field keeps what the user is typing.
    fn apply_typed(&mut self, id: String, shown: String, i: usize, key: &'static str, value: Value, cx: &mut Context<Self>) {
        self.synced.insert(id, shown);
        let ent = cx.entity();
        cx.defer(move |cx| ent.update(cx, |e, cx| e.set(i, key, value, cx)));
    }

    /// A number field with −/+ buttons (Shift: ×10).
    #[allow(clippy::too_many_arguments)]
    fn number(&mut self, i: usize, key: &'static str, cur: f64, (min, max, step): (f64, f64, f64), int: bool, t: &Theme, window: &mut Window, cx: &mut Context<Self>) -> gpui::AnyElement {
        let id = format!("fxn-{i}-{key}");
        let shown = fmt_number(cur, int);
        let (typed, field, focused) = self.synced_field_focus(id.clone(), &shown, "", window, cx);
        // A value in range applies as it is typed; one out of range (a first digit on the
        // way to a bigger number) waits for Enter or for the field to lose the focus, and
        // then becomes the nearest limit.
        if let Some(typed) = &typed
            && let Some(to) = typed_number(typed, (min, max), int, focused)
        {
            self.number_typed(id.clone(), i, key, cur, to, int, cx);
        }
        let on_enter = typed.and_then(|t| typed_number(&t, (min, max), int, false));
        let enter_id = id.clone();
        let field = div()
            .on_key_down(cx.listener(move |e, ev: &gpui::KeyDownEvent, _, cx| {
                if ev.keystroke.key == "enter"
                    && let Some(to) = on_enter
                {
                    e.number_typed(enter_id.clone(), i, key, cur, to, int, cx);
                }
            }))
            .child(field);
        let step_btn = |name: &'static str, dir: f64, cx: &mut Context<Self>| {
            bare_icon_button(name, ElementId::Name(format!("fx-{i}-{key}-{name}").into()), t).size(px(24.0)).on_click(cx.listener(move |e, ev: &gpui::ClickEvent, _, cx| {
                let d = if ev.modifiers().shift { dir * 10.0 } else { dir };
                let nv = ((cur + d * step).clamp(min, max) * 1000.0).round() / 1000.0;
                e.set(i, key, if int { json!(nv.round() as i64) } else { json!(nv) }, cx)
            }))
        };
        // Same rounded, darker box as the shared stepper and segmented controls.
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap_0p5()
            .p(px(2.0))
            .rounded(px(t.radius))
            .bg(t.bg_alt)
            .border_1()
            .border_color(t.border)
            .child(step_btn("minus", -1.0, cx))
            .child(div().w(px(72.0)).child(field))
            .child(step_btn("plus", 1.0, cx))
            .into_any_element()
    }

    /// Set number field `id` (showing `cur`) to `to` from [`typed_number`].
    #[allow(clippy::too_many_arguments)]
    fn number_typed(&mut self, id: String, i: usize, key: &'static str, cur: f64, (value, reset): (f64, bool), int: bool, cx: &mut Context<Self>) {
        // (NaN: the text wasn't a number; only the shown text goes back.)
        let changed = value.is_finite() && (value - cur).abs() > 1e-9;
        if changed {
            let v = if int { json!(value as i64) } else { json!(value) };
            // Typed in range: the field keeps the text; else it shows the value.
            let shown = if reset { String::new() } else { fmt_number(value, int) };
            self.apply_typed(id, shown, i, key, v, cx);
        } else if reset {
            // Nothing to change, but the field shows the value again.
            self.synced.insert(id, String::new());
            cx.notify();
        }
    }

    /// A control for one parameter of effect `i`.
    fn control(&mut self, i: usize, p: &ParamInfo, t: &Theme, window: &mut Window, cx: &mut Context<Self>) -> gpui::AnyElement {
        let v = self.preset.effects[i].effect.get_param(p.key);
        let key = p.key;
        match &p.kind {
            ParamKind::Int { min, max, step } => {
                let cur = v.as_i64().unwrap_or(0) as f64;
                self.number(i, key, cur, (*min as f64, *max as f64, (*step).max(1) as f64), true, t, window, cx)
            }
            ParamKind::Float { min, max, step } => {
                let cur = v.as_f64().unwrap_or(0.0);
                self.number(i, key, cur, (*min, *max, if *step > 0.0 { *step } else { 0.1 }), false, t, window, cx)
            }
            ParamKind::Bool => {
                let on = v.as_bool().unwrap_or(false);
                switch(ElementId::Name(format!("fx-{i}-{key}").into()), on, t).on_click(cx.listener(move |e, _, _, cx| e.set(i, key, json!(!on), cx))).into_any_element()
            }
            ParamKind::Color => {
                let cur = v.as_str().and_then(CRgba::parse).unwrap_or(CRgba::BLACK);
                let mut row_el = div().flex().flex_wrap().items_center().gap_1();
                row_el = row_el.child(div().size(px(22.0)).rounded_md().bg(from_core(cur)).border_2().border_color(t.accent));
                // Swatches keep the current opacity, except "fully transparent", which
                // would make every swatch look like it does nothing.
                let alpha = if cur.0[3] == 0 { 255 } else { cur.0[3] };
                for &sw in SWATCHES {
                    let c = CRgba([(sw >> 16) as u8, (sw >> 8) as u8, sw as u8, alpha]);
                    row_el = row_el.child(
                        color_swatch(ElementId::Name(format!("fx-{i}-{key}-{sw:06x}").into()), gpui::rgb(sw), 16.0, false, t.border)
                            .on_click(cx.listener(move |e, _, _, cx| e.set(i, key, json!(c.hex()), cx))),
                    );
                }
                let id = format!("fxc-{i}-{key}");
                let (typed, field) = self.synced_field(id.clone(), &cur.hex(), "#rrggbbaa", window, cx);
                if let Some(c) = typed.and_then(|s| CRgba::parse(s.trim())).filter(|c| *c != cur) {
                    self.apply_typed(id, c.hex(), i, key, json!(c.hex()), cx);
                }
                row_el.child(div().w(px(110.0)).child(field)).into_any_element()
            }
            ParamKind::Text | ParamKind::Path => {
                let cur = v.as_str().unwrap_or("").to_string();
                let id = format!("fxt-{i}-{key}");
                let (typed, field) = self.synced_field(id.clone(), &cur, "", window, cx);
                if let Some(typed) = typed {
                    self.apply_typed(id, typed.clone(), i, key, json!(typed), cx);
                }
                let folder = key == "folder";
                let browse = matches!(p.kind, ParamKind::Path).then(|| {
                    icon_button("folder", if folder { tr("Choose Folder…") } else { tr("Choose File…") }, t).id(ElementId::Name(format!("fxb-{i}-{key}").into())).on_click(cx.listener(
                        move |_, _, _, cx| {
                            cx.spawn(async move |this, cx| {
                                let filters: &[(&str, &[&str])] = if folder { &[] } else { crate::ui::dialogs::IMAGE_FILTER };
                                let r = cx.background_spawn(async move { crate::ui::dialogs::open_file_dialog(if folder { tr("Choose Folder") } else { tr("Choose Image") }, false, folder, filters) }).await;
                                let _ = this.update(cx, |e, cx| match r {
                                    Ok(v) => {
                                        if let Some(pth) = v.into_iter().next() {
                                            e.set(i, key, json!(pth.display().to_string()), cx);
                                        }
                                    }
                                    Err(err) => {
                                        crate::trail::error("file dialog failed", &err);
                                        e.error = Some(trf!("Cannot open the file dialog: {error}", error = format!("{err:#}")));
                                        cx.notify();
                                    }
                                });
                            })
                            .detach();
                        },
                    ))
                });
                div().flex().gap_1().items_center().child(div().flex_1().min_w(px(140.0)).child(field)).children(browse).into_any_element()
            }
            ParamKind::Choice(options) => {
                let cur = v.as_str().unwrap_or("").to_string();
                let mut seg = div().flex().flex_wrap().gap_1();
                for &o in options.iter() {
                    let sel = o == cur;
                    seg = seg.child(
                        button(ElementId::Name(format!("fxo-{i}-{key}-{o}").into()), choice_label(o), if sel { ButtonKind::Primary } else { ButtonKind::Normal }, t)
                            .h(px(26.0))
                            .on_click(cx.listener(move |e, _, _, cx| e.set(i, key, json!(o), cx))),
                    );
                }
                seg.into_any_element()
            }
            ParamKind::Anchor => {
                let cur = v.as_str().unwrap_or("").to_string();
                let mut grid = div().flex().flex_wrap().w(px(3.0 * 22.0 + 6.0)).gap(px(2.0));
                for &a in ANCHORS.iter() {
                    let sel = a == cur;
                    let tip: &'static str = match a {
                        "top_left" => tr("Top Left"),
                        "top" => tr("Top"),
                        "top_right" => tr("Top Right"),
                        "left" => tr("Left"),
                        "center" => tr("Center"),
                        "right" => tr("Right"),
                        "bottom_left" => tr("Bottom Left"),
                        "bottom" => tr("Bottom"),
                        _ => tr("Bottom Right"),
                    };
                    grid = grid.child(
                        div()
                            .id(ElementId::Name(format!("fxa-{i}-{key}-{a}").into()))
                            .size(px(20.0))
                            .rounded_sm()
                            .border_1()
                            .border_color(t.border)
                            .bg(if sel { t.accent } else { t.surface })
                            .cursor_pointer()
                            .tooltip(tooltip_text(tip))
                            .on_click(cx.listener(move |e, _, _, cx| e.set(i, key, json!(a), cx))),
                    );
                }
                grid.into_any_element()
            }
            ParamKind::Gradient => {
                let mut row_el = div().flex().flex_wrap().gap_1();
                for (j, (name, g)) in gradient_presets().into_iter().enumerate() {
                    let (a, b) = (g.stops[0].1, g.stops[1].1);
                    let val = serde_json::to_value(&g).unwrap_or(Value::Null);
                    row_el = row_el.child(
                        div()
                            .id(ElementId::Name(format!("fxg-{i}-{key}-{j}").into()))
                            .w(px(38.0))
                            .h(px(22.0))
                            .rounded_md()
                            .border_1()
                            .border_color(t.border)
                            .overflow_hidden()
                            .cursor_pointer()
                            .flex()
                            .tooltip(tooltip_text(tr(name)))
                            .child(div().flex_1().h_full().bg(from_core(a)))
                            .child(div().flex_1().h_full().bg(from_core(b)))
                            .on_click(cx.listener(move |e, _, _, cx| e.set(i, key, val.clone(), cx))),
                    );
                }
                row_el.into_any_element()
            }
        }
    }
}

impl Render for EffectsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let root = self.render_root(window, cx);
        crate::ui::csd::frame(root, window, cx)
    }
}

impl EffectsView {
    fn render_root(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement + gpui::Styled + use<> {
        self.stale.drain(window);
        let t = Theme::get(cx).clone();
        let preview = self.preview.clone();
        let mut list = div().flex().flex_col().gap_1();
        let n_effects = self.preset.effects.len();
        if n_effects == 0 {
            list = list.child(div().p_3().rounded(px(t.radius)).border_1().border_color(with_alpha(t.border, 0.6)).child(muted(tr("No effects yet. Add one below."), &t)));
        }
        for i in 0..n_effects {
            let EffectStep { enabled, effect: e } = self.preset.effects[i].clone();
            let sel = self.selected == Some(i);
            let mut params = div().flex().flex_col().gap_1();
            let fold = motion::fold(ElementId::Name(format!("fx-fold-{i}").into()), sel, window, cx);
            if fold.visible() {
                for p in e.params() {
                    let ctl = self.control(i, &p, &t, window, cx);
                    params = params.child(
                        div().flex().flex_wrap().items_center().justify_between().gap_x_3().gap_y_1().min_h(px(34.0)).child(div().text_sm().text_color(t.text).child(tr(p.label))).child(ctl),
                    );
                }
            }
            list = list.child(
                div()
                    .id(ElementId::Name(format!("fx-{i}").into()))
                    .p_2()
                    .rounded(px(t.radius))
                    .bg(t.surface)
                    .border_1()
                    .border_color(if sel { with_alpha(t.accent, 0.7) } else { with_alpha(t.border, 0.6) })
                    .child(
                        div()
                            .id(ElementId::Name(format!("fxh-{i}").into()))
                            .flex()
                            .items_center()
                            .gap_1()
                            .cursor_pointer()
                            .on_click(cx.listener(move |v, _, _, cx| {
                                v.selected = if v.selected == Some(i) { None } else { Some(i) };
                                cx.notify();
                            }))
                            .child(motion::fold_arrow("chevron-right", 0.5, fold.progress, t.text_muted, 14.0))
                            .child(category_badge(e.category(), 24.0, &t).when(!enabled, |d| d.opacity(0.4)))
                            .child(
                                div()
                                    .when(!enabled, |d| d.opacity(0.5))
                                    .flex_1()
                                    .min_w_0()
                                    .flex()
                                    .items_baseline()
                                    .gap_1p5()
                                    .child(div().flex_none().text_xs().text_color(t.text_muted).child(format!("{}.", i + 1)))
                                    .child(div().min_w_0().truncate().text_sm().font_weight(gpui::FontWeight::MEDIUM).child(tr(e.name()))),
                            )
                            .child(
                                switch(ElementId::Name(format!("fx-on-{i}").into()), enabled, &t).tooltip(tooltip_text(if enabled { tr("Turn Off") } else { tr("Turn On") })).on_click(cx.listener(move |v, _, _, cx| {
                                    cx.stop_propagation();
                                    if let Some(e) = v.preset.effects.get_mut(i) {
                                        e.enabled = !e.enabled;
                                        v.changed(cx);
                                    }
                                })),
                            )
                            .child(
                                icon_button("chevron-up", tr("Move Up"), &t)
                                    .size(px(26.0))
                                    .when(i == 0, |d| d.opacity(0.35))
                                    .on_click(cx.listener(move |v, _, _, cx| {
                                        cx.stop_propagation();
                                        if i > 0 {
                                            v.preset.effects.swap(i, i - 1);
                                            v.selected = v.selected.map(|s| if s == i { i - 1 } else if s == i - 1 { i } else { s });
                                            v.changed(cx);
                                        }
                                    })),
                            )
                            .child(
                                icon_button("chevron-down", tr("Move Down"), &t)
                                    .size(px(26.0))
                                    .when(i + 1 == n_effects, |d| d.opacity(0.35))
                                    .on_click(cx.listener(move |v, _, _, cx| {
                                        cx.stop_propagation();
                                        if i + 1 < v.preset.effects.len() {
                                            v.preset.effects.swap(i, i + 1);
                                            v.selected = v.selected.map(|s| if s == i { i + 1 } else if s == i + 1 { i } else { s });
                                            v.changed(cx);
                                        }
                                    })),
                            )
                            .child(icon_button("copy", tr("Duplicate"), &t).size(px(26.0)).on_click(cx.listener(move |v, _, _, cx| {
                                cx.stop_propagation();
                                if let Some(e) = v.preset.effects.get(i).cloned() {
                                    v.preset.effects.insert(i + 1, e);
                                    v.selected = Some(i + 1);
                                    v.changed(cx);
                                }
                            })))
                            .child(icon_button("trash", tr("Remove"), &t).size(px(26.0)).on_click(cx.listener(move |v, _, _, cx| {
                                cx.stop_propagation();
                                if i < v.preset.effects.len() {
                                    v.preset.effects.remove(i);
                                    v.selected = match v.selected {
                                        Some(s) if s == i => None,
                                        Some(s) if s > i => Some(s - 1),
                                        s => s,
                                    };
                                    v.changed(cx);
                                }
                            }))),
                    )
                    .when(fold.visible(), |d| d.child(fold.wrap(0.0, div().mt_2().pt_2().px_1().border_t_1().border_color(with_alpha(t.border, 0.6)).child(params)))),
            );
        }
        let adding = motion::fold("fx-add-fold", self.adding, window, cx);
        let catalog = adding.visible().then(|| self.effect_picker(&t, window, cx));
        let can_apply = self.apply_to_image && self.image.is_some();
        let preview_label = match &self.image {
            Some((_, name)) => trf!("Preview: {name}", name),
            None => tr("Preview: sample image").to_string(),
        };
        let rendering = self.rendering;
        div()
            .size_full()
            .flex()
            .bg(t.bg)
            .text_color(t.text)
            .theme_font(&t)
            .child(
                div().flex_1().min_w_0().p_4().flex().flex_col().gap_2().child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(div().id("fx-preview-label").flex_1().min_w_0().truncate().text_sm().text_color(t.text_muted).tooltip(text_tooltip(preview_label.clone())).child(preview_label))
                        .when(rendering, |d| d.child(div().text_xs().text_color(t.text_muted).child(tr("Updating…"))))
                        .when_some(self.error.clone(), |d, e| d.child(div().id("fx-error").max_w(px(360.0)).truncate().text_xs().text_color(t.danger).tooltip(text_tooltip(e.clone())).child(e)))
                        .when(!self.apply_to_image, |d| {
                            d.child(icon_text_button("fx-preview-pick", "image", tr("Preview Image…"), ButtonKind::Normal, &t).on_click(cx.listener(|_, _, _, cx| {
                                cx.spawn(async move |this, cx| {
                                    let r = cx.background_spawn(async { crate::ui::dialogs::open_file_dialog(tr("Choose Preview Image"), false, false, crate::ui::dialogs::IMAGE_FILTER) }).await;
                                    match r {
                                        Ok(v) => {
                                            if let Some(p) = v.into_iter().next() {
                                                let _ = this.update(cx, |v, cx| v.load_preview(p, cx));
                                            }
                                        }
                                        Err(e) => {
                                            crate::trail::error("file dialog failed", &e);
                                            let _ = this.update(cx, |v, cx| {
                                                v.error = Some(trf!("Cannot open the file dialog: {error}", error = format!("{e:#}")));
                                                cx.notify();
                                            });
                                        }
                                    }
                                })
                                .detach();
                            })))
                        }),
                ).child(div().flex_1().min_h_0().child(
                    canvas(
                        |_, _, _| {},
                        move |b, _, w, _| {
                            if let Some(img) = preview.clone() {
                                let s = img.size(0);
                                let (iw, ih) = (s.width.0 as f32, s.height.0 as f32);
                                let sc = (f32::from(b.size.width) / iw).min(f32::from(b.size.height) / ih).min(1.0);
                                let r = Bounds::centered_at(b.center(), size(px(iw * sc), px(ih * sc)));
                                let _ = w.paint_image(b, r, Default::default(), 0.0, img, 0, false);
                            }
                        },
                    )
                    .size_full(),
                )),
            )
            .child(
                div()
                    .id("fx-side")
                    .w(px(440.0))
                    .flex_none()
                    .h_full()
                    .flex()
                    .flex_col()
                    .bg(t.bg_alt)
                    .border_l_1()
                    .border_color(t.border)
                    // The effect list scrolls; the buttons stay at the bottom.
                    .child(
                        crate::ui::scroll::scrolls("fx-side-scroll", div().id("fx-side-scroll").flex_1().min_h_0().child(
                            div()
                                .p_3()
                                .flex()
                                .flex_col()
                                .gap_2()
                                .child(div().id("fx-title").min_w_0().truncate().tooltip(text_tooltip(self.preset.name.clone())).child(heading(self.preset.name.clone(), &t)))
                                .child(muted(
                                    if self.deleted {
                                        tr("Click an effect to edit its settings. Effects run from top to bottom; changes apply to this image only.")
                                    } else {
                                        tr("Click an effect to edit its settings. Effects run from top to bottom; changes are saved automatically.")
                                    },
                                    &t,
                                ))
                                .child(list)
                                .when(!self.adding, |d| {
                                    d.child(icon_text_button("add-fx", "plus", tr("Add Effect"), ButtonKind::Normal, &t).on_click(cx.listener(|v, _, _, cx| {
                                        v.adding = true;
                                        cx.notify();
                                    })))
                                })
                                .when_some(catalog, |d, c| d.child(adding.wrap(8.0, c))),
                        )),
                    )
                    .child(
                        div()
                            .p_3()
                            .border_t_1()
                            .border_color(t.border)
                            .flex()
                            .gap_2()
                            .justify_end()
                            .child(button("fx-close", if can_apply { tr("Cancel") } else { tr("Close") }, ButtonKind::Normal, &t).on_click(|_, w, _| w.remove_window()))
                            .when(can_apply, |d| {
                                d.child(button("apply", tr("Apply"), ButtonKind::Primary, &t).on_click(cx.listener(|v, _, w, cx| {
                                    let Some((src, _)) = v.image.clone() else { return };
                                    let effects = v.preset.active();
                                    if let Some(f) = v.on_apply.clone() {
                                        cx.spawn(async move |_, cx| {
                                            let img = cx.background_spawn(async move { captare_image::effects::apply((*src).clone(), &effects) }).await;
                                            cx.update(|cx| f(img, cx));
                                        })
                                        .detach();
                                        w.remove_window();
                                        return;
                                    }
                                    let task = AppState::config(cx).task.clone();
                                    cx.spawn(async move |_, cx| {
                                        let img = cx.background_spawn(async move { captare_image::effects::apply((*src).clone(), &effects) }).await;
                                        let mut t = task;
                                        t.after_capture.retain(|x| *x != captare_core::AfterCaptureTask::AddImageEffects);
                                        if let Err(e) = crate::pipeline::process_image(img, Default::default(), t, cx).await {
                                            cx.update(|cx| crate::pipeline::error(tr("Task failed"), &e, cx));
                                        }
                                    })
                                    .detach();
                                    w.remove_window();
                                })))
                            }),
                    ),
            )
    }
}

/// The effect categories, in the order the list shows them, with their icons.
const CATEGORIES: [(&str, &str); 4] = [("Adjustments", "color"), ("Filters", "effects"), ("Drawings", "pen"), ("Manipulations", "crop")];

fn category_icon(category: &str) -> &'static str {
    CATEGORIES.iter().find(|(c, _)| *c == category).map_or("effects", |(_, i)| i)
}

/// A category's icon on a tinted square.
fn category_badge(category: &str, side: f32, t: &Theme) -> gpui::Div {
    div()
        .flex_none()
        .size(px(side))
        .rounded(px(t.radius.min(side / 3.0)))
        .bg(with_alpha(t.accent, 0.14))
        .flex()
        .items_center()
        .justify_center()
        .child(icon(category_icon(category), t.accent, side * 0.6))
}

/// What an effect does, in a few words.
fn about(e: &ImageEffect) -> &'static str {
    use ImageEffect::*;
    match e {
        More { .. } => "",
        Resize { .. } => tr("Set an exact width and height"),
        Scale { .. } => tr("Make it larger or smaller by a percentage"),
        Rotate { .. } => tr("Turn it by any angle"),
        FlipHorizontal => tr("Mirror it left to right"),
        FlipVertical => tr("Mirror it top to bottom"),
        Crop { .. } => tr("Cut away the edges"),
        AutoCrop { .. } => tr("Cut away plain borders"),
        RoundedCorners { .. } => tr("Round off the corners"),
        Canvas { .. } => tr("Add space around it"),
        ForceProportions { .. } => tr("Fit it to a fixed aspect ratio"),
        Skew { .. } => tr("Slant it sideways or up and down"),
        Border { .. } => tr("A plain border around it"),
        Padding { .. } => tr("Transparent space around it"),
        DrawBorder { .. } => tr("A border with gradients and dashes"),
        Background { .. } => tr("Fill see-through parts with a color"),
        BackgroundGradient { .. } => tr("Put it on a gradient"),
        DrawBackgroundImage { .. } => tr("Put it on a picture"),
        DrawCheckerboard { .. } => tr("Show see-through parts as a checkerboard"),
        Watermark { .. } => tr("Stamp text in a corner"),
        WatermarkImage { .. } => tr("Stamp a logo in a corner"),
        DrawImage { .. } => tr("Place another picture on it"),
        DrawText { .. } => tr("Write text on it"),
        DrawTextEx { .. } => tr("Text with outline and shadow"),
        DrawParticles { .. } => tr("Scatter pictures across it"),
        Alpha { .. } => tr("Make it partly see-through"),
        BlackWhite => tr("Only black and white, no grays"),
        Brightness { .. } => tr("Lighter or darker"),
        Colorize { .. } => tr("Tint it with one color"),
        Contrast { .. } => tr("More or less difference between light and dark"),
        Gamma { .. } => tr("Brighten or darken the midtones"),
        Grayscale => tr("Remove the color"),
        Hue { .. } => tr("Shift every color around the color wheel"),
        Invert => tr("Turn it into a negative"),
        MatrixColor { .. } => tr("Mix the color channels by hand"),
        Polaroid => tr("A faded instant-photo look"),
        ReplaceColor { .. } => tr("Swap one color for another"),
        Saturation { .. } => tr("Stronger or weaker colors"),
        SelectiveColor { .. } => tr("Adjust one range of colors"),
        Sepia => tr("An old brown photo look"),
        Blur { .. } => tr("Soften it evenly"),
        ColorDepth { .. } => tr("Fewer bits for each color"),
        EdgeDetect => tr("Keep only the edges"),
        Emboss => tr("A raised, stamped look"),
        GaussianBlur { .. } => tr("A smooth, natural blur"),
        Glow { .. } => tr("A soft light around it"),
        MatrixConvolution { .. } => tr("Your own filter kernel"),
        MeanRemoval => tr("A strong sharpen"),
        Outline { .. } => tr("A line around its shape"),
        Pixelate { .. } => tr("Big square pixels"),
        Reflection { .. } => tr("A mirror image below it"),
        RgbSplit { .. } => tr("Shift the red, green and blue apart"),
        Shadow { .. } => tr("A shadow behind it"),
        Sharpen => tr("Crisper details"),
        Slice { .. } => tr("Cut it into shifted strips"),
        Smooth => tr("Even out small specks"),
        TornEdge { .. } => tr("Ragged, torn paper edges"),
        WaveEdge { .. } => tr("Wavy edges"),
        AutoContrast => tr("Stretch the tones to the full range"),
        Exposure { .. } => tr("Like a longer or shorter exposure"),
        Levels { .. } => tr("Set the black, white and middle points"),
        Posterize { .. } => tr("Fewer shades, poster-like"),
        Solarize { .. } => tr("Invert the brightest tones"),
        Threshold { .. } => tr("Black or white by brightness"),
        Vibrance { .. } => tr("Boost dull colors, spare strong ones"),
        TemperatureTint { .. } => tr("Warmer or cooler, greener or pinker"),
        ChannelSwap { .. } => tr("Swap the red, green and blue"),
        Vignette { .. } => tr("Darken the edges"),
        AddNoise { .. } => tr("Add film grain"),
        MotionBlur { .. } => tr("A blur in one direction"),
        MedianFilter { .. } => tr("Remove noise, keep the edges"),
        UnsharpMask { .. } => tr("Sharpen with fine control"),
        WindowFrame { .. } => tr("A window title bar around it"),
        DrawLine { .. } => tr("Draw a straight line at coordinates"),
        DrawShape { .. } => tr("Draw a rectangle or ellipse at coordinates"),
        InnerShadow { .. } => tr("A shadow inside the edges"),
        EdgeFeather { .. } => tr("Fade the edges out"),
        GradientOverlay { .. } => tr("Lay a gradient over it"),
    }
}

impl EffectsView {
    /// The list of effects to add: a search box, the categories as tabs and the effects as
    /// even cards with what each does.
    fn effect_picker(&mut self, t: &Theme, window: &mut Window, cx: &mut Context<Self>) -> gpui::Div {
        let (edited, field) = edited_search_field(ElementId::Name("fx-add-search".into()), &self.add_query, tr("Search Effects"), window, cx);
        if let Some(q) = edited {
            self.add_query = q;
        }
        let search = captare_core::search::Search::new(&self.add_query);
        let fits = |e: &ImageEffect| search.is_empty() || search.text(tr(e.name()), false) || search.text(e.name(), false) || search.text(about(e), false) || search.name(tr(e.name()));
        let effects: Vec<ImageEffect> = ImageEffect::catalog_by_category()
            .into_iter()
            .filter(|(c, _)| search.is_empty() && self.add_category.is_none_or(|a| a == *c) || !search.is_empty())
            .flat_map(|(_, list)| list)
            .filter(|e| fits(e))
            .collect();
        let tabs = {
            // One strip, like the other switches in the app.
            let mut d = div().flex().gap(px(2.0)).p(px(2.0)).rounded(px(t.radius)).bg(t.bg_alt).border_1().border_color(t.border);
            let all = std::iter::once((None, tr("All"))).chain(CATEGORIES.iter().map(|(c, _)| (Some(*c), tr(c))));
            for (k, (cat, label)) in all.enumerate() {
                let on = search.is_empty() && self.add_category == cat;
                d = d.child(
                    div()
                        .id(ElementId::Name(format!("fx-cat-{k}").into()))
                        .flex_auto()
                        .px_1p5()
                        .h(px(24.0))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(px((t.radius - 2.0).max(2.0)))
                        .text_xs()
                        .whitespace_nowrap()
                        .cursor_pointer()
                        .when(on, |d| d.bg(t.accent).text_color(t.accent_text))
                        .when(!on, |d| d.text_color(t.text_muted).hover(|s| s.bg(t.surface_hover)))
                        .child(label)
                        .on_click(cx.listener(move |v, _, _, cx| {
                            v.add_category = cat;
                            v.add_query.clear();
                            cx.notify();
                        })),
                );
            }
            d
        };
        let mut grid = div().grid().grid_cols(2).gap_1p5();
        for (j, e) in effects.iter().enumerate() {
            let e = e.clone();
            let what = about(&e);
            grid = grid.child(
                div()
                    .id(ElementId::Name(format!("fx-pick-{}", e.name()).into()))
                    .min_w_0()
                    .p_2()
                    .flex()
                    .items_start()
                    .gap_2()
                    .rounded(px(t.radius))
                    .bg(t.surface)
                    .border_1()
                    .border_color(with_alpha(t.border, 0.6))
                    .cursor_pointer()
                    .hover(|s| s.bg(t.surface_hover).border_color(with_alpha(t.accent, 0.6)))
                    .tooltip(text_tooltip(format!("{}\n{}", tr(e.name()), what).trim_end().to_string()))
                    .child(category_badge(e.category(), 28.0, t))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .child(div().truncate().text_sm().font_weight(gpui::FontWeight::MEDIUM).child(tr(e.name())))
                            .child(div().text_xs().line_height(gpui::relative(1.35)).line_clamp(2).text_color(t.text_muted).child(what)),
                    )
                    .on_click(cx.listener(move |v, _, _, cx| {
                        log::debug!("image effect added: {} (#{j} in the list)", e.name());
                        v.preset.effects.push(e.clone().into());
                        v.selected = Some(v.preset.effects.len() - 1);
                        v.adding = false;
                        v.changed(cx);
                    })),
            );
        }
        div()
            .p_2()
            .flex()
            .flex_col()
            .gap_2()
            .rounded(px(t.radius))
            .bg(t.bg)
            .border_1()
            .border_color(t.border)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(div().flex_1().text_sm().font_weight(gpui::FontWeight::SEMIBOLD).child(tr("Add Effect")))
                    .child(icon_button("close", tr("Close"), t).size(px(24.0)).on_click(cx.listener(|v, _, _, cx| {
                        v.adding = false;
                        cx.notify();
                    }))),
            )
            .child(div().flex().items_center().gap_1().child(div().flex_1().min_w_0().child(field)).child(search_help("fx-add-search-help", &self.add_query, t)))
            .child(tabs)
            .child(if effects.is_empty() {
                muted(search_problem(&self.add_query).unwrap_or_else(|| tr("No effect matches the search").to_string()), t).into_any_element()
            } else {
                grid.into_any_element()
            })
    }
}

fn open_window(image: Option<(RgbaImage, String)>, apply_to_image: bool, preset: EffectPreset, cx: &mut App) {
    open_window_with(image, apply_to_image, preset, None, cx)
}

/// Show `preset` on a capture before it goes on; an error when the window was closed.
pub fn ask(image: RgbaImage, preset: EffectPreset, cx: &mut App) -> futures::channel::oneshot::Receiver<RgbaImage> {
    let (tx, rx) = futures::channel::oneshot::channel();
    let tx = std::cell::Cell::new(Some(tx));
    let done: ApplyFn = std::rc::Rc::new(move |img, _| {
        if let Some(tx) = tx.take() {
            let _ = tx.send(img);
        }
    });
    open_window_with(Some((image, tr("Capture").into())), true, preset, Some(done), cx);
    rx
}

/// The effect browser on an image held elsewhere (the editor): the catalogue, settings
/// and live preview of a preset; "Apply" gives the result to `on_apply`.
pub fn open_on_image(image: RgbaImage, label: String, on_apply: ApplyFn, cx: &mut App) {
    let preset = AppState::config(cx).effect_presets.first().cloned().unwrap_or(EffectPreset { name: "Default".into(), effects: vec![] });
    open_window_with(Some((image, label)), true, preset, Some(on_apply), cx)
}

fn open_window_with(image: Option<(RgbaImage, String)>, apply_to_image: bool, preset: EffectPreset, on_apply: Option<ApplyFn>, cx: &mut App) {
    let bounds = crate::ui::window::centered_bounds(1180.0, 760.0, (80.0, 80.0), cx);
    let opts = crate::ui::window::app_window_options(crate::ui::window::title(&trf!("Image Effects: {name}", name = preset.name)), bounds, (760.0, 480.0));
    let want_last_capture = image.is_none();
    // From the editor: a scratch copy, so trying effects on an image doesn't change the
    // user's saved preset.
    let scratch = on_apply.is_some();
    match crate::ui::window::open(cx, opts, move |_, cx| {
        cx.new(|cx| {
            let mut v = EffectsView {
                image: image.map(|(i, n)| (Arc::new(i), n)),
                apply_to_image,
                preset,
                preview: None,
                stale: Default::default(),
                generation: 0,
                rendering: false,
                in_flight: false,
                adding: false,
                add_query: String::new(),
                add_category: None,
                selected: None,
                save_pending: false,
                deleted: scratch,
                error: None,
                synced: Default::default(),
                on_apply,
            };
            #[cfg(debug_assertions)]
            match crate::debug_hooks::value(crate::debug_hooks::EFFECTS).as_deref() {
                Some("add") => v.adding = true,
                Some(n) => v.selected = n.parse().ok().filter(|i| *i < v.preset.effects.len()),
                None => {}
            }
            v.rerender(cx);
            if want_last_capture {
                v.preview_last_capture(cx);
            }
            v
        })
    }) {
        Ok(h) => {
            let mut list = cx.try_global::<EffectWindows>().map(|w| w.0.clone()).unwrap_or_default();
            list.retain(|w| w.read(cx).is_ok());
            list.push(h);
            cx.set_global(EffectWindows(list));
        }
        Err(e) => log::error!("cannot open the Image Effects window: {e:#}"),
    }
}

impl EffectsView {
    /// Preview on the newest image capture, when there is one (else the sample stays).
    fn preview_last_capture(&mut self, cx: &mut Context<Self>) {
        let hist = AppState::get(cx).history.clone();
        cx.spawn(async move |this, cx| {
            let path = cx
                .background_spawn(async move {
                    let q = captare_core::history::HistoryQuery { kind: Some(captare_core::history::EntryKind::Image), limit: 20, ..Default::default() };
                    let entries = hist.lock().ok()?.query(&q).inspect_err(|e| log::debug!("image effects: no capture to preview on: {e:#}")).ok()?;
                    entries.into_iter().filter_map(|e| e.file_path).find(|p| p.is_file())
                })
                .await;
            if let Some(p) = path {
                let _ = this.update(cx, |v, cx| {
                    if v.image.is_none() {
                        v.load_preview(p, cx);
                    }
                });
            }
        })
        .detach();
    }
}

/// Open windows whose changes go to the preset called `name`.
fn windows_of(name: &str, cx: &mut App) -> Vec<WindowHandle<EffectsView>> {
    let list = cx.try_global::<EffectWindows>().map(|w| w.0.clone()).unwrap_or_default();
    list.into_iter().filter(|h| h.read(cx).is_ok_and(|v| !v.deleted && v.preset.name == name)).collect()
}

/// A preset was changed in one window: show that in the others that have it open, whose next
/// change would undo it otherwise.
fn preset_edited(p: &EffectPreset, cx: &mut App) {
    for h in windows_of(&p.name, cx) {
        let _ = h.update(cx, |v, _, cx| {
            if v.preset.effects != p.effects {
                v.preset.effects = p.effects.clone();
                v.selected = v.selected.filter(|i| *i < p.effects.len());
                v.rerender(cx);
                cx.notify();
            }
        });
    }
}

/// A preset was renamed on the Image Effects page: follow it in the windows that have it open.
pub fn preset_renamed(old: &str, new: &str, cx: &mut App) {
    for h in windows_of(old, cx) {
        let new = new.to_string();
        let _ = h.update(cx, |v, window, cx| {
            crate::ui::csd::set_title(window, &crate::ui::window::title(&trf!("Image Effects: {name}", name = new)));
            v.preset.name = new;
            cx.notify();
        });
    }
}

/// A preset was deleted on the Image Effects page: close its editor window. One that works on
/// an image stays, without saving to the preset any more.
pub fn preset_deleted(name: &str, cx: &mut App) {
    for h in windows_of(name, cx) {
        let _ = h.update(cx, |v, window, _| {
            if v.apply_to_image {
                v.deleted = true;
            } else {
                window.remove_window();
            }
        });
    }
}

pub fn open(path: PathBuf, cx: &mut App) {
    let preset = AppState::config(cx).effect_presets.first().cloned().unwrap_or(EffectPreset { name: "Default".into(), effects: vec![] });
    cx.spawn(async move |cx| {
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let img = cx.background_spawn(async move { captare_image::encode::open(&path) }).await;
        cx.update(|cx| match img {
            Ok(img) => open_window(Some((img, name)), true, preset, cx),
            Err(e) => crate::pipeline::error(tr("Cannot open image"), &e, cx),
        });
    })
    .detach();
}

/// Edit a preset (focusing its window when it is already open).
pub fn open_preset(name: String, cx: &mut App) {
    if let Some(h) = windows_of(&name, cx).into_iter().find(|h| h.read(cx).is_ok_and(|v| !v.apply_to_image)) {
        let _ = h.update(cx, |_, window, _| crate::ui::window::raise(window));
        return;
    }
    let preset = AppState::config(cx).effect_preset(&name).cloned().unwrap_or(EffectPreset { name, effects: vec![] });
    open_window(None, false, preset, cx);
}

/// `base`, or `base (2)`, `base (3)`… whichever no preset uses yet.
pub fn unique_preset_name(c: &Config, base: &str) -> String {
    let base = base.trim();
    let base = if base.is_empty() { "Preset" } else { base };
    let taken = |n: &str| c.effect_presets.iter().any(|p| p.name == n);
    if !taken(base) {
        return base.to_string();
    }
    (2..).map(|i| format!("{base} ({i})")).find(|n| !taken(n)).unwrap_or_default()
}

/// Rename a preset and every setting that refers to it by name.
pub fn rename_preset(c: &mut Config, old: &str, new: &str) -> Result<(), String> {
    let new = new.trim();
    if new.is_empty() {
        return Err(tr("The name cannot be empty.").into());
    }
    if new != old && c.effect_presets.iter().any(|p| p.name == new) {
        return Err(trf!("A preset named \"{name}\" already exists.", name = new));
    }
    let Some(p) = c.effect_presets.iter_mut().find(|p| p.name == old) else {
        return Err(trf!("There is no preset named \"{name}\".", name = old));
    };
    p.name = new.to_string();
    let fix = |r: &mut Option<String>| {
        if r.as_deref() == Some(old) {
            *r = Some(new.to_string());
        }
    };
    fix(&mut c.task.effects_preset);
    for w in &mut c.workflows {
        if let Some(t) = &mut w.task {
            fix(&mut t.effects_preset);
        }
    }
    if c.beautify_preset == old {
        c.beautify_preset = new.to_string();
    }
    Ok(())
}

/// Delete a preset; settings that used it fall back to the default (first) preset.
pub fn delete_preset(c: &mut Config, name: &str) {
    c.effect_presets.retain(|p| p.name != name);
    let clear = |r: &mut Option<String>| {
        if r.as_deref() == Some(name) {
            *r = None;
        }
    };
    clear(&mut c.task.effects_preset);
    for w in &mut c.workflows {
        if let Some(t) = &mut w.task {
            clear(&mut t.effects_preset);
        }
    }
    // As a rename follows it: a later preset given the same name must not take its place.
    if c.beautify_preset == name {
        c.beautify_preset = Config::default().beautify_preset;
    }
}

/// Presets from an exported file: one preset or a list, as JSON, or TOML with
/// `[[effect_presets]]` tables (a Captare config). Names are made unique.
pub fn import_presets(c: &mut Config, text: &str) -> Result<Vec<String>, String> {
    let presets: Vec<EffectPreset> = if let Ok(p) = serde_json::from_str::<EffectPreset>(text) {
        vec![p]
    } else if let Ok(v) = serde_json::from_str::<Vec<EffectPreset>>(text) {
        v
    } else {
        #[derive(serde::Deserialize)]
        struct File {
            #[serde(default)]
            effect_presets: Vec<EffectPreset>,
        }
        match toml::from_str::<File>(text) {
            Ok(f) if !f.effect_presets.is_empty() => f.effect_presets,
            _ => return Err(tr("The file is not an exported effect preset.").into()),
        }
    };
    if presets.is_empty() {
        return Err(tr("The file has no presets.").into());
    }
    let mut names = Vec::new();
    for mut p in presets {
        p.name = unique_preset_name(c, &p.name);
        names.push(p.name.clone());
        c.effect_presets.push(p);
    }
    Ok(names)
}

/// A preset as pretty JSON (what [`import_presets`] reads back).
pub fn export_preset(p: &EffectPreset) -> String {
    serde_json::to_string_pretty(p).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use captare_core::effects::ImageEffect;

    /// Effects run at full size and only the result shrinks, so a pixel border keeps its
    /// share of the picture: a 3000 px image with a 30 px border shows it as 1 % per side.
    #[test]
    fn preview_shrinks_only_the_result() {
        let big = RgbaImage::from_pixel(3000, 1000, image::Rgba([255, 255, 255, 255]));
        let out = captare_image::effects::apply(big, &[ImageEffect::Border { width: 30, color: CRgba::BLACK }]);
        let full_w = out.width();
        let shown = preview_of(out);
        assert!(shown.width() <= PREVIEW_MAX.0 && shown.height() <= PREVIEW_MAX.1);
        let k = shown.width() as f32 / full_w as f32;
        let border_px = shown.enumerate_pixels().filter(|(_, y, p)| *y == shown.height() / 2 && p.0[0] < 128).count() as f32 / 2.0;
        let expect = (full_w - 3000) as f32 / 2.0 * k;
        assert!((border_px - expect).abs() <= 1.5, "{border_px} vs {expect}");
        let small = RgbaImage::from_pixel(10, 10, image::Rgba([0, 0, 0, 255]));
        assert_eq!(preview_of(small.clone()), small);
    }

    #[test]
    fn option_labels_read_well() {
        assert_eq!(pretty("keep_aspect"), "Keep Aspect");
        assert_eq!(pretty("dont_resize"), "Don't Resize");
        assert_eq!(pretty("percentage_of_canvas"), "Percentage of Canvas");
    }

    fn config() -> Config {
        Config { effect_presets: vec![EffectPreset::new("A", [ImageEffect::Grayscale]), EffectPreset::new("B", [])], ..Default::default() }
    }

    #[test]
    fn number_text() {
        assert_eq!(fmt_number(12.0, true), "12");
        assert_eq!(fmt_number(1.5, false), "1.5");
        assert_eq!(fmt_number(0.25, false), "0.25");
        assert_eq!(fmt_number(135.0, false), "135");
        assert_eq!(fmt_number(-0.0001, false), "0");
    }

    #[test]
    fn number_fields_wait_for_out_of_range_text() {
        let r = (10.0, 500.0);
        // "2" on the way to "25": nothing yet while typing, the limit once done.
        assert_eq!(typed_number("2", r, true, true), None);
        assert_eq!(typed_number("2", r, true, false), Some((10.0, true)));
        assert_eq!(typed_number("25", r, true, true), Some((25.0, false)));
        assert_eq!(typed_number("900", r, true, false), Some((500.0, true)));
        assert_eq!(typed_number(" 12.6 ", r, true, true), Some((13.0, false)));
        assert_eq!(typed_number("-", r, false, true), None);
        assert!(typed_number("-", r, false, false).is_some_and(|(v, reset)| v.is_nan() && reset));
    }

    #[test]
    fn unique_names() {
        let mut c = config();
        assert_eq!(unique_preset_name(&c, "C"), "C");
        assert_eq!(unique_preset_name(&c, " A "), "A (2)");
        c.effect_presets.push(EffectPreset { name: "A (2)".into(), effects: vec![] });
        assert_eq!(unique_preset_name(&c, "A"), "A (3)");
        assert_eq!(unique_preset_name(&c, "  "), "Preset");
    }

    #[test]
    fn rename_updates_references() {
        let mut c = config();
        c.task.effects_preset = Some("A".into());
        c.beautify_preset = "A".into();
        let mut wt = c.task.clone();
        wt.effects_preset = Some("A".into());
        c.workflows.push(captare_core::Workflow { name: "w".into(), action: captare_core::HotkeyAction::OpenHistory, shortcut: None, enabled: true, task: Some(wt) });
        assert!(rename_preset(&mut c, "A", "B").is_err(), "names stay unique");
        assert!(rename_preset(&mut c, "A", " ").is_err());
        assert!(rename_preset(&mut c, "Z", "Y").is_err());
        rename_preset(&mut c, "A", " Renamed ").unwrap();
        assert_eq!(c.effect_presets[0].name, "Renamed");
        assert_eq!(c.task.effects_preset.as_deref(), Some("Renamed"));
        assert_eq!(c.beautify_preset, "Renamed");
        assert_eq!(c.workflows.last().unwrap().task.as_ref().unwrap().effects_preset.as_deref(), Some("Renamed"));
        // Renaming to the same name is fine.
        rename_preset(&mut c, "Renamed", "Renamed").unwrap();
    }

    #[test]
    fn delete_clears_references() {
        let mut c = config();
        c.task.effects_preset = Some("A".into());
        c.beautify_preset = "A".into();
        delete_preset(&mut c, "A");
        assert_eq!(c.effect_presets.len(), 1);
        assert_eq!(c.task.effects_preset, None);
        assert_eq!(c.beautify_preset, Config::default().beautify_preset, "the Beautify task goes back to its default");
    }

    #[test]
    fn export_import_round_trip() {
        let mut c = config();
        let text = export_preset(&c.effect_presets[0]);
        assert_eq!(import_presets(&mut c, &text).unwrap(), vec!["A (2)".to_string()]);
        assert_eq!(c.effect_presets[2].effects, vec![ImageEffect::Grayscale.into()]);
        let list = serde_json::to_string(&vec![c.effect_presets[1].clone()]).unwrap();
        assert_eq!(import_presets(&mut c, &list).unwrap(), vec!["B (2)".to_string()]);
        let toml_text = "[[effect_presets]]\nname = \"T\"\n[[effect_presets.effects]]\ntype = \"grayscale\"\n";
        assert_eq!(import_presets(&mut c, toml_text).unwrap(), vec!["T".to_string()]);
        assert!(import_presets(&mut c, "not a preset").is_err());
        assert!(import_presets(&mut c, "[]").is_err());
    }
}
