//! Image Size, Canvas Size and New Image dialogs (ShareX's Image menu dialogs).

use super::*;
use crate::ui::widgets::{button, text_field};

fn parse_num(s: &str) -> Option<i64> {
    s.trim().trim_end_matches("px").trim().parse::<i64>().ok()
}

/// Height for `w` keeping the aspect ratio of `orig` (at least 1).
pub(super) fn keep_ratio(orig: (i32, i32), w: i64) -> i64 {
    if orig.0 <= 0 {
        return orig.1.max(1) as i64;
    }
    ((w as f64 * orig.1 as f64 / orig.0 as f64).round() as i64).max(1)
}

/// The size to resize to. With the ratio locked, the field edited last gives the other.
fn new_size(orig: (i32, i32), typed: (Option<i64>, Option<i64>), keep: bool, by_height: bool) -> (u32, u32) {
    const MAX: i64 = captare_image::MAX_DIMENSION as i64;
    let mut w = typed.0.unwrap_or(orig.0 as i64).clamp(1, MAX);
    let mut h = typed.1.unwrap_or(orig.1 as i64).clamp(1, MAX);
    if keep {
        if by_height {
            w = keep_ratio((orig.1, orig.0), h);
        }
        w = w.min(MAX);
        if !by_height || w == MAX {
            h = keep_ratio(orig, w);
        }
        if h > MAX {
            (w, h) = (keep_ratio((orig.1, orig.0), MAX), MAX);
        }
    }
    (w as u32, h as u32)
}

/// What the width and height fields held last, to tell which one was edited last.
struct SizeFields {
    w: String,
    h: String,
    by_height: bool,
}

impl SizeFields {
    fn see(&mut self, w: &str, h: &str) {
        if w != self.w {
            self.by_height = false;
        } else if h != self.h {
            self.by_height = true;
        }
        (self.w, self.h) = (w.into(), h.into());
    }
}

const BG: [(u32, &str, CRgba); 3] = [(0, n_("Transparent"), CRgba::TRANSPARENT), (1, n_("White"), CRgba::WHITE), (2, n_("Black"), CRgba::BLACK)];

impl Editor {
    pub(super) fn open_dialog(&mut self, d: Dialog) {
        did!("editor: dialog {d:?}");
        self.dialog_keep_ratio = true;
        self.dialog_color = if d == Dialog::NewImage { CRgba::WHITE } else { CRgba::TRANSPARENT };
        self.key_for = None;
        if d == Dialog::Recent {
            self.recent = recent::list();
        }
        self.menu = Some(Menu::Dialog(d));
    }

    fn color_choice(&self, id: &'static str, theme: &Theme, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let ent = cx.entity();
        let cur = BG.iter().find(|b| b.2 == self.dialog_color).map(|b| b.0).unwrap_or(0);
        segmented(
            id,
            &BG.map(|b| (b.0, tr(b.1))),
            &cur,
            move |v, cx| {
                ent.update(cx, |e, cx| {
                    e.dialog_color = BG[v as usize].2;
                    cx.notify();
                })
            },
            theme,
        )
    }

    pub(super) fn dialog(&self, d: Dialog, theme: &Theme, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let region = self.doc.region();
        let field = |key: &'static str, init: String, window: &mut Window, cx: &mut Context<Self>| text_field(gpui::ElementId::Name(key.into()), init, "0", window, cx);
        let row = |label: &'static str, el: gpui::AnyElement| {
            div().flex().items_center().gap_3().child(div().w(px(110.0)).text_sm().text_color(theme.text_muted).child(label)).child(div().flex_1().child(el))
        };
        let mut card = div()
            .w(px(400.0))
            .p_4()
            .flex()
            .flex_col()
            .gap_3()
            .rounded_lg()
            .bg(theme.bg)
            .border_1()
            .border_color(theme.border)
            .shadow_lg()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation());
        let cancel = button("dlg-cancel", tr("Cancel"), ButtonKind::Normal, theme).on_click(cx.listener(|e, _, _, cx| {
            e.menu = None;
            cx.notify();
        }));
        match d {
            Dialog::Recent => {
                let hover = theme.surface_hover;
                let rows = self.recent.iter().enumerate().map(|(i, p)| {
                    let p = p.clone();
                    let name = p.file_name().unwrap_or_default().to_string_lossy().into_owned();
                    let folder = p.parent().map(|d| d.display().to_string()).unwrap_or_default();
                    div()
                        .id(gpui::ElementId::Name(format!("recent-{i}").into()))
                        .px_2()
                        .py_1()
                        .rounded_md()
                        .cursor_pointer()
                        .hover(move |s| s.bg(hover))
                        .tooltip(crate::ui::widgets::text_tooltip(p.display().to_string()))
                        .child(div().text_sm().truncate().child(name))
                        .child(div().text_xs().text_color(theme.text_muted).truncate().child(folder))
                        .on_click(cx.listener(move |e, _, _, cx| {
                            e.menu = None;
                            open_file(p.clone(), cx);
                            cx.notify();
                        }))
                });
                let none = self.recent.is_empty();
                card = card
                    .child(div().text_base().child(tr("Recent Images")))
                    .child(if none { div().text_sm().text_color(theme.text_muted).child(tr("No image files opened yet")) } else { div().flex().flex_col().children(rows) })
                    .child(
                        div()
                            .flex()
                            .justify_end()
                            .gap_2()
                            .when(!none, |d| {
                                d.child(button("dlg-forget", tr("Clear List"), ButtonKind::Normal, theme).on_click(cx.listener(|e, _, _, cx| {
                                    recent::clear();
                                    e.recent.clear();
                                    cx.notify();
                                })))
                            })
                            .child(cancel),
                    );
            }
            Dialog::Shortcuts => {
                let ordered: Vec<(Tool, &'static str)> = self.prefs.ordered_tools().into_iter().flatten().map(|(t, ic, ..)| (t, ic)).collect();
                let count = ordered.len();
                let mut rows = div().id("dlg-tools-scroll").max_h(px(360.0)).flex().flex_col().gap_1();
                for (idx, (t, ic)) in ordered.into_iter().enumerate() {
                    let waiting = self.key_for == Some(t);
                    let name = t.tip(&Default::default());
                    let name = name.rfind(['(', '（']).map_or(name.to_string(), |i| name[..i].trim_end().to_string());
                    let key = if waiting { "…".to_string() } else { t.key_in(&self.prefs.keys).to_uppercase() };
                    let hidden = self.prefs.hidden_tools.iter().any(|k| k == t.key());
                    let t_key = t.key();
                    rows = rows.child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1p5()
                            .px_1()
                            .py_0p5()
                            .rounded_md()
                            .child(icon(ic, if hidden { theme.border } else { theme.text_muted }, 15.0))
                            .child(div().flex_1().min_w_0().truncate().text_sm().text_color(if hidden { theme.text_muted } else { theme.text }).child(name))
                            .child(
                                button(
                                    gpui::ElementId::Name(format!("vis-{t_key}").into()),
                                    if hidden { tr("Hidden") } else { tr("Shown") },
                                    ButtonKind::Normal,
                                    theme,
                                )
                                .on_click(cx.listener(move |e, _, _, cx| {
                                    if let Some(pos) = e.prefs.hidden_tools.iter().position(|k| k == t_key) {
                                        e.prefs.hidden_tools.remove(pos);
                                    } else if e.prefs.hidden_tools.len() + 1 < count {
                                        e.prefs.hidden_tools.push(t_key.to_string());
                                    }
                                    e.save_prefs();
                                    cx.notify();
                                })),
                            )
                            .child(
                                button(gpui::ElementId::Name(format!("up-{t_key}").into()), "↑", ButtonKind::Normal, theme)
                                    .on_click(cx.listener(move |e, _, _, cx| {
                                        if idx > 0 {
                                            e.prefs.ensure_tool_order();
                                            if let Some(pos) = e.prefs.tool_order.iter().position(|k| k == t_key)
                                                && pos > 0
                                            {
                                                e.prefs.tool_order.swap(pos, pos - 1);
                                                e.save_prefs();
                                                cx.notify();
                                            }
                                        }
                                    })),
                            )
                            .child(
                                button(gpui::ElementId::Name(format!("dn-{t_key}").into()), "↓", ButtonKind::Normal, theme)
                                    .on_click(cx.listener(move |e, _, _, cx| {
                                        if idx + 1 < count {
                                            e.prefs.ensure_tool_order();
                                            if let Some(pos) = e.prefs.tool_order.iter().position(|k| k == t_key)
                                                && pos + 1 < e.prefs.tool_order.len()
                                            {
                                                e.prefs.tool_order.swap(pos, pos + 1);
                                                e.save_prefs();
                                                cx.notify();
                                            }
                                        }
                                    })),
                            )
                            .child(
                                button(gpui::ElementId::Name(format!("key-{t_key}").into()), key, if waiting { ButtonKind::Primary } else { ButtonKind::Normal }, theme).w(px(44.0)).on_click(
                                    cx.listener(move |e, _, window, cx| {
                                        e.key_for = (e.key_for != Some(t)).then_some(t);
                                        e.focus.focus(window, cx);
                                        cx.notify();
                                    }),
                                ),
                            ),
                    );
                }
                card = card
                    .w(px(520.0))
                    .child(div().text_base().child(tr("Tool Shortcuts")))
                    .child(div().text_xs().text_color(theme.text_muted).child(tr("Click a key, then press the letter or the number (2 to 9) you want. A key in use is swapped.")))
                    .child(div().text_xs().text_color(theme.text_muted).child(tr("Show, hide or reorder tools on the toolbar.")))
                    .child(crate::ui::scroll::scrolls("dlg-tools-scroll", rows))
                    .child(
                        div()
                            .flex()
                            .justify_end()
                            .gap_2()
                            .child(button("dlg-keys-reset", tr("Reset"), ButtonKind::Normal, theme).on_click(cx.listener(|e, _, _, cx| {
                                e.key_for = None;
                                e.prefs.keys.clear();
                                e.prefs.hidden_tools.clear();
                                e.prefs.tool_order.clear();
                                e.save_prefs();
                                cx.notify();
                            })))
                            .child(button("dlg-ok", tr("Done"), ButtonKind::Primary, theme).on_click(cx.listener(|e, _, _, cx| {
                                e.menu = None;
                                e.key_for = None;
                                cx.notify();
                            }))),
                    );
            }
            Dialog::ImageSize => {
                let (ws, w_el) = field("dlg-iw", region.w.to_string(), window, cx);
                let (hs, h_el) = field("dlg-ih", region.h.to_string(), window, cx);
                let keep = self.dialog_keep_ratio;
                let orig = (region.w, region.h);
                let last = window.use_keyed_state("dlg-last", cx, move |_, _| SizeFields { w: orig.0.to_string(), h: orig.1.to_string(), by_height: false });
                let (typed_w, typed_h) = (ws.read(cx).as_str().to_string(), hs.read(cx).as_str().to_string());
                if last.read(cx).w != typed_w || last.read(cx).h != typed_h {
                    last.update(cx, |l, _| l.see(&typed_w, &typed_h));
                }
                let ent = cx.entity();
                let mut presets = div().flex().flex_wrap().gap_1();
                for (i, pct) in [25u32, 50, 75, 150, 200].into_iter().enumerate() {
                    presets = presets.child(button(gpui::ElementId::Name(format!("dlg-pct-{i}").into()), format!("{pct}%"), ButtonKind::Normal, theme).on_click(cx.listener(
                        move |e, _, _, cx| {
                            let w = (orig.0 as i64 * pct as i64 / 100).max(1);
                            let h = (orig.1 as i64 * pct as i64 / 100).max(1);
                            e.menu = None;
                            e.resize_image(w as u32, h as u32, cx);
                        },
                    )));
                }
                card = card
                    .child(div().text_base().child(tr("Image Size")))
                    .child(div().text_xs().text_color(theme.text_muted).child(trf!("Current Size: {w} × {h} px · Annotations are scaled too", w = region.w, h = region.h)))
                    .child(row(tr("Width"), w_el.into_any_element()))
                    .child(row(tr("Height"), h_el.into_any_element()))
                    .child(
                        row(
                            "",
                            crate::ui::widgets::switch("dlg-keep", keep, theme)
                                .on_click(cx.listener(move |e, _, _, cx| {
                                    e.dialog_keep_ratio = !keep;
                                    cx.notify();
                                }))
                                .into_any_element(),
                        )
                        .child(div().text_sm().child(tr("Keep Aspect Ratio"))),
                    )
                    .child(row(
                        tr("Interpolation"),
                        segmented(
                            "dlg-interp",
                            &[(ImageFilter::Nearest, tr("Nearest")), (ImageFilter::Bilinear, tr("Bilinear")), (ImageFilter::Bicubic, tr("Bicubic"))],
                            &self.prefs.image_filter,
                            move |v, cx| {
                                ent.update(cx, |e, cx| {
                                    e.prefs.image_filter = v;
                                    cx.notify();
                                })
                            },
                            theme,
                        )
                        .into_any_element(),
                    ))
                    .child(row(tr("Scale"), presets.into_any_element()))
                    .child(div().flex().justify_end().gap_2().child(cancel).child(button("dlg-ok", tr("Resize"), ButtonKind::Primary, theme).on_click(cx.listener(
                        move |e, _, _, cx| {
                            let typed = (parse_num(ws.read(cx).as_str()), parse_num(hs.read(cx).as_str()));
                            let (w, h) = new_size(orig, typed, e.dialog_keep_ratio, last.read(cx).by_height);
                            e.menu = None;
                            e.resize_image(w, h, cx);
                        },
                    ))));
            }
            Dialog::CanvasSize => {
                let (ts, t_el) = field("dlg-ct", "0".into(), window, cx);
                let (rs, r_el) = field("dlg-cr", "0".into(), window, cx);
                let (bs, b_el) = field("dlg-cb", "0".into(), window, cx);
                let (ls, l_el) = field("dlg-cl", "0".into(), window, cx);
                card = card
                    .child(div().text_base().child(tr("Canvas Size")))
                    .child(div().text_xs().text_color(theme.text_muted).child(trf!("Current Size: {w} × {h} px · Negative values trim the edges", w = region.w, h = region.h)))
                    .child(row(tr("Top"), t_el.into_any_element()))
                    .child(row(tr("Right"), r_el.into_any_element()))
                    .child(row(tr("Bottom"), b_el.into_any_element()))
                    .child(row(tr("Left"), l_el.into_any_element()))
                    .child(row(tr("Background"), self.color_choice("dlg-cbg", theme, cx).into_any_element()))
                    .child(div().flex().justify_end().gap_2().child(cancel).child(button("dlg-ok", tr("Apply"), ButtonKind::Primary, theme).on_click(cx.listener(
                        move |e, _, _, cx| {
                            let v = |s: &Entity<EditableTextState>, cx: &App| parse_num(s.read(cx).as_str()).unwrap_or(0).clamp(-16_384, 16_384) as i32;
                            let (t, r, b, l) = (v(&ts, cx), v(&rs, cx), v(&bs, cx), v(&ls, cx));
                            let color = e.dialog_color;
                            e.menu = None;
                            e.resize_canvas(t, r, b, l, color, cx);
                        },
                    ))));
            }
            Dialog::NewImage => {
                let (ws, w_el) = field("dlg-nw", "800".into(), window, cx);
                let (hs, h_el) = field("dlg-nh", "600".into(), window, cx);
                card = card
                    .child(div().text_base().child(tr("New Image")))
                    .child(row(tr("Width"), w_el.into_any_element()))
                    .child(row(tr("Height"), h_el.into_any_element()))
                    .child(row(tr("Background"), self.color_choice("dlg-nbg", theme, cx).into_any_element()))
                    .child(div().flex().justify_end().gap_2().child(cancel).child(button("dlg-ok", tr("Create"), ButtonKind::Primary, theme).on_click(cx.listener(
                        move |e, _, _, cx| {
                            let w = parse_num(ws.read(cx).as_str()).unwrap_or(800).clamp(1, 16_384) as u32;
                            let h = parse_num(hs.read(cx).as_str()).unwrap_or(600).clamp(1, 16_384) as u32;
                            let color = e.dialog_color;
                            e.menu = None;
                            e.new_image(w, h, color, cx);
                        },
                    ))));
            }
        }
        div().absolute().top_0().left_0().size_full().flex().items_center().justify_center().bg(with_alpha(theme.bg, 0.5)).child(card)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_field_edited_last_gives_the_size() {
        let orig = (800, 600);
        let mut f = SizeFields { w: "800".into(), h: "600".into(), by_height: false };
        f.see("800", "300");
        assert!(f.by_height);
        assert_eq!(new_size(orig, (Some(800), Some(300)), true, f.by_height), (400, 300));
        f.see("80", "300");
        assert!(!f.by_height);
        assert_eq!(new_size(orig, (Some(80), Some(300)), true, f.by_height), (80, 60));
        f.see("80", "300");
        assert!(!f.by_height, "nothing was edited since");
        assert_eq!(new_size(orig, (Some(80), Some(300)), false, true), (80, 300));
        assert_eq!(new_size(orig, (None, None), true, false), orig_size(orig));
        // Both sides stay within the limit, in proportion.
        assert_eq!(new_size((400, 100), (None, Some(30_000)), true, true), (32_768, 8192));
        assert_eq!(new_size((100, 400), (Some(30_000), None), true, false), (8192, 32_768));
    }

    fn orig_size(o: (i32, i32)) -> (u32, u32) {
        (o.0 as u32, o.1 as u32)
    }

    #[test]
    fn numbers_and_ratio() {
        assert_eq!(parse_num(" 120 "), Some(120));
        assert_eq!(parse_num("64px"), Some(64));
        assert_eq!(parse_num("-8"), Some(-8));
        assert_eq!(parse_num("abc"), None);
        assert_eq!(keep_ratio((200, 100), 50), 25);
        assert_eq!(keep_ratio((3, 1000), 1), 333);
        assert_eq!(keep_ratio((0, 7), 5), 7);
        assert_eq!(keep_ratio((1000, 1), 10), 1);
    }
}
