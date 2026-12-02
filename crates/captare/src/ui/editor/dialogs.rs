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

const BG: [(u32, &str, CRgba); 3] = [(0, n_("Transparent"), CRgba::TRANSPARENT), (1, n_("White"), CRgba::WHITE), (2, n_("Black"), CRgba::BLACK)];

impl Editor {
    pub(super) fn open_dialog(&mut self, d: Dialog) {
        self.dialog_keep_ratio = true;
        self.dialog_color = if d == Dialog::NewImage { CRgba::WHITE } else { CRgba::TRANSPARENT };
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
            Dialog::ImageSize => {
                let (ws, w_el) = field("dlg-iw", region.w.to_string(), window, cx);
                let (hs, h_el) = field("dlg-ih", region.h.to_string(), window, cx);
                let keep = self.dialog_keep_ratio;
                let orig = (region.w, region.h);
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
                            let w = parse_num(ws.read(cx).as_str()).unwrap_or(orig.0 as i64).clamp(1, 32_768);
                            let h = if e.dialog_keep_ratio { keep_ratio(orig, w) } else { parse_num(hs.read(cx).as_str()).unwrap_or(orig.1 as i64) }.clamp(1, 32_768);
                            e.menu = None;
                            e.resize_image(w as u32, h as u32, cx);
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
