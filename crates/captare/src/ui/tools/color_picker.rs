//! The color picker tool: saturation/value square, hue strip and screen picking.

use super::*;
use crate::i18n::tr;
use gpui::ElementId;

/// As many as fit in one row.
const RECENT: usize = 12;

fn recent_file() -> PathBuf {
    captare_core::paths::data_dir().join("recent-colors.json")
}

pub(super) fn recent() -> Vec<Color> {
    let list: Vec<String> = std::fs::read(recent_file()).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
    list.iter().filter_map(|c| Color::parse(c)).take(RECENT).collect()
}

fn add_recent(list: &mut Vec<Color>, c: Color) {
    list.retain(|r| (r.r, r.g, r.b) != (c.r, c.g, c.b));
    list.insert(0, Color { a: 255, ..c });
    list.truncate(RECENT);
}

impl ToolView {
    pub(super) fn color_picker(&mut self, t: &Theme, window: &mut Window, cx: &mut Context<Self>) -> gpui::AnyElement {
        let (h, s, v) = self.s.hsv;
        let col = self.s.color.unwrap_or(Color::from_hsv(h, s, v));
        let hue_col = Color::from_hsv(h, 1.0, 1.0);
        let swatch = gpui::rgb(u32::from_be_bytes([0, col.r, col.g, col.b]));
        let hue_rgb = gpui::rgb(u32::from_be_bytes([0, hue_col.r, hue_col.g, hue_col.b]));
        let sv_view = cx.entity();
        let hue_view = cx.entity();
        let sv = canvas(
            |b, _, _| b,
            move |b, _, w, _| {
                // Saturation/value square: draw as columns of vertical gradients.
                let steps = 32;
                let cw = f32::from(b.size.width) / steps as f32;
                let chh = f32::from(b.size.height) / steps as f32;
                for i in 0..steps {
                    for j in 0..steps {
                        let c = Color::from_hsv(h, i as f32 / (steps - 1) as f32, 1.0 - j as f32 / (steps - 1) as f32);
                        w.paint_quad(fill(
                            Bounds::new(point(b.origin.x + px(i as f32 * cw), b.origin.y + px(j as f32 * chh)), size(px(cw + 0.5), px(chh + 0.5))),
                            gpui::rgb(u32::from_be_bytes([0, c.r, c.g, c.b])),
                        ));
                    }
                }
                let p = point(b.origin.x + b.size.width * s, b.origin.y + b.size.height * (1.0 - v));
                w.paint_quad(
                    crate::ui::widgets::outline(Bounds::centered_at(p, size(px(12.0), px(12.0))), gpui::rgb(0xffffff), gpui::BorderStyle::Solid)
                        .corner_radii(px(6.0))
                        .border_widths(px(2.0)),
                );
            },
        )
        .size_full();
        let hue_bar = canvas(
            |b, _, _| b,
            move |b, _, w, _| {
                let steps = 60;
                let hh = f32::from(b.size.height) / steps as f32;
                for j in 0..steps {
                    let c = Color::from_hsv(j as f32 / steps as f32 * 360.0, 1.0, 1.0);
                    w.paint_quad(fill(
                        Bounds::new(point(b.origin.x, b.origin.y + px(j as f32 * hh)), size(b.size.width, px(hh + 0.5))),
                        gpui::rgb(u32::from_be_bytes([0, c.r, c.g, c.b])),
                    ));
                }
                let y = b.origin.y + b.size.height * (h / 360.0);
                w.paint_quad(crate::ui::widgets::outline(
                    Bounds::new(point(b.origin.x - px(2.0), y - px(3.0)), size(b.size.width + px(4.0), px(6.0))),
                    gpui::rgb(0xffffff),
                    gpui::BorderStyle::Solid,
                ));
            },
        )
        .size_full();

        let (hh, hs, hl) = col.hsl();
        let (c1, m1, y1, k1) = col.cmyk();
        let rows = [
            ("hex", "HEX", col.hex()),
            ("rgb", "RGB", col.rgb_string()),
            ("hsl", "HSL", format!("hsl({hh:.0}, {:.0}%, {:.0}%)", hs * 100.0, hl * 100.0)),
            ("hsv", "HSV", format!("{h:.0}°, {:.0}%, {:.0}%", s * 100.0, v * 100.0)),
            ("cmyk", "CMYK", format!("{:.0}, {:.0}, {:.0}, {:.0}", c1 * 100.0, m1 * 100.0, y1 * 100.0, k1 * 100.0)),
            ("decimal", tr("Decimal"), col.decimal().to_string()),
        ];
        let rows: Vec<_> = rows
            .into_iter()
            .map(|(kind, label, value)| {
                let (typed, field) = edited_text_field(ElementId::Name(format!("color-{kind}").into()), &value, "".into(), window, cx);
                if let Some(c) = typed.and_then(|s| Color::parse_as(kind, &s)).filter(|c| (c.r, c.g, c.b) != (col.r, col.g, col.b)) {
                    let view = cx.entity();
                    cx.defer(move |cx| {
                        view.update(cx, |v, cx| {
                            v.set_color(c);
                            cx.notify();
                        })
                    });
                }
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(div().w(px(56.0)).flex_none().text_xs().text_color(t.text_muted).child(label))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .on_key_down(cx.listener(move |v, ev: &gpui::KeyDownEvent, _, cx| {
                                if ev.keystroke.key == "enter" {
                                    v.keep_color(cx);
                                }
                            }))
                            .child(field),
                    )
                    .child(icon_button("copy", tr("Copy"), t).id(ElementId::Name(format!("copy-{kind}").into())).on_click(cx.listener(move |v, _, _, cx| {
                        let s = value.clone();
                        v.keep_color(cx);
                        cx.background_spawn(async move { crate::trail::failed("cannot copy the text", captare_capture::clipboard::set_text(s)) }).detach();
                    })))
            })
            .collect();
        let recent = self.s.recent_colors.iter().enumerate().map(|(i, c)| {
            let c = *c;
            color_swatch(ElementId::Name(format!("recent-color-{i}").into()), gpui::rgb(u32::from_be_bytes([0, c.r, c.g, c.b])), 18.0, false, t.border)
                .tooltip(text_tooltip(c.hex()))
                .on_click(cx.listener(move |v, _, _, cx| {
                    v.set_color(c);
                    cx.notify();
                }))
        });
        let recent = (!self.s.recent_colors.is_empty())
            .then(|| div().absolute().left_0().top(px(272.0)).w(px(298.0)).flex().flex_col().gap_1().child(div().text_xs().text_color(t.text_muted).child(tr("Recent Colors"))).child(div().flex().gap(px(6.0)).children(recent)));
        div()
            .relative()
            .flex()
            .gap_4()
            .size_full()
            .child(
                div()
                    .id("sv")
                    .size(px(260.0))
                    .rounded_md()
                    .overflow_hidden()
                    .cursor_pointer()
                    .on_mouse_down(MouseButton::Left, cx.listener(|v, ev: &MouseDownEvent, _, cx| v.pick_sv(ev.position, cx)))
                    .on_mouse_move(cx.listener(|v, ev: &MouseMoveEvent, _, cx| {
                        if ev.pressed_button == Some(MouseButton::Left) {
                            v.pick_sv(ev.position, cx)
                        }
                    }))
                    .child(sv)
                    .child(canvas(move |b, _, cx| sv_view.update(cx, |v, _| v.s.sv_bounds = b), |_, _, _, _| {}).absolute().top_0().left_0().size_full()),
            )
            .child(
                div()
                    .id("hue")
                    .w(px(22.0))
                    .h(px(260.0))
                    .rounded_md()
                    .overflow_hidden()
                    .cursor_pointer()
                    .on_mouse_down(MouseButton::Left, cx.listener(|v, ev: &MouseDownEvent, _, cx| v.pick_hue(ev.position, cx)))
                    .on_mouse_move(cx.listener(|v, ev: &MouseMoveEvent, _, cx| {
                        if ev.pressed_button == Some(MouseButton::Left) {
                            v.pick_hue(ev.position, cx)
                        }
                    }))
                    .child(hue_bar)
                    .child(canvas(move |b, _, cx| hue_view.update(cx, |v, _| v.s.hue_bounds = b), |_, _, _, _| {}).absolute().top_0().left_0().size_full()),
            )
            .child(
                div()
                    .flex_1()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .flex()
                            .gap_2()
                            .child(div().h(px(56.0)).flex_1().rounded_md().bg(swatch).border_1().border_color(t.border))
                            .child(div().h(px(56.0)).w(px(24.0)).rounded_md().bg(hue_rgb)),
                    )
                    .child(div().text_sm().text_color(t.text_muted).child(col.name()))
                    .children(rows)
                    .child(div().flex_1())
                    .child(icon_text_button("screen", "color", tr("Pick from Screen"), ButtonKind::Primary, t).on_click(cx.listener(|v, _, _, cx| v.pick_screen(cx)))),
            )
            .children(recent)
            .into_any_element()
    }

    pub(super) fn set_color(&mut self, c: Color) {
        let (h, s, v) = c.hsv();
        // Grays have no hue, black has no saturation either: the marks stay where they are.
        self.s.hsv = (if s > 0.0 && v > 0.0 { h } else { self.s.hsv.0 }, if v > 0.0 { s } else { self.s.hsv.1 }, v);
        self.s.color = Some(Color { a: 255, ..c });
    }

    /// Remember the color shown.
    fn keep_color(&mut self, cx: &mut Context<Self>) {
        let Some(c) = self.s.color else { return };
        add_recent(&mut self.s.recent_colors, c);
        let list: Vec<String> = self.s.recent_colors.iter().map(Color::hex).collect();
        cx.background_spawn(async move {
            let json = serde_json::to_vec(&list).unwrap_or_default();
            if let Err(e) = captare_core::fsutil::atomic_write(&recent_file(), &json, 0o600) {
                log::warn!("cannot save the recent colors: {e:#}");
            }
        })
        .detach();
        cx.notify();
    }

    pub(super) fn pick_sv(&mut self, p: gpui::Point<gpui::Pixels>, cx: &mut Context<Self>) {
        let b = self.s.sv_bounds;
        let (bw, bh) = (f32::from(b.size.width), f32::from(b.size.height));
        if bw > 0.0 && bh > 0.0 {
            let s = ((f32::from(p.x - b.origin.x)) / bw).clamp(0.0, 1.0);
            let v = 1.0 - ((f32::from(p.y - b.origin.y)) / bh).clamp(0.0, 1.0);
            self.s.hsv.1 = s;
            self.s.hsv.2 = v;
            self.s.color = Some(Color::from_hsv(self.s.hsv.0, s, v));
            cx.notify();
        }
    }

    pub(super) fn pick_hue(&mut self, p: gpui::Point<gpui::Pixels>, cx: &mut Context<Self>) {
        let b = self.s.hue_bounds;
        let bh = f32::from(b.size.height);
        if bh > 0.0 {
            let h = (f32::from(p.y - b.origin.y) / bh).clamp(0.0, 0.9999) * 360.0;
            self.s.hsv.0 = h;
            self.s.color = Some(Color::from_hsv(h, self.s.hsv.1, self.s.hsv.2));
            cx.notify();
        }
    }

    pub(super) fn pick_screen(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let Some(c) = pick_screen_color(cx).await else {
                return;
            };
            let _ = this.update(cx, |v, cx| {
                let col = Color { r: c[0], g: c[1], b: c[2], a: 255 };
                v.set_color(col);
                v.keep_color(cx);
            });
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recent_colors_have_no_doubles() {
        let mut l = Vec::new();
        for i in 0..20 {
            add_recent(&mut l, Color::rgb(i, 0, 0));
        }
        add_recent(&mut l, Color::rgba(15, 0, 0, 40));
        assert_eq!((l.len(), l[0], l[1]), (RECENT, Color::rgb(15, 0, 0), Color::rgb(19, 0, 0)));
    }
}
