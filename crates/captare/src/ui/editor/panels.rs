//! Tool palette and the tool-options bar (ShareX "Tool options").

use super::*;
use crate::ui::widgets::{bare_icon_button, button, selectable, stepper, text_tooltip};

/// One step of the strength, in the range of the shape's own kind: the zoom of a lens must
/// not become the radius of a blur selected with it.
fn step_strength(g: Group, s: &mut Style, d: f32, shift: bool) {
    s.effect_strength = match g {
        // ShareX: 100-1000% in steps of 100.
        Group::Magnify => (s.effect_strength + d).clamp(1.0, 10.0),
        Group::Spotlight => (s.effect_strength + d * if shift { 25.0 } else { 5.0 }).clamp(15.0, 100.0),
        Group::Blur | Group::Pixelate => (s.effect_strength + d * if shift { 10.0 } else { 1.0 }).clamp(1.0, 200.0),
        _ => return,
    }
}

impl Editor {
    pub(super) fn toolbar(&self, theme: &Theme, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let mut tools = div().id("editor-tools").flex().flex_col().gap_0p5().p_1().bg(theme.bg_alt).border_r_1().border_color(theme.border);
        for entry in self.prefs.ordered_tools() {
            match entry {
                None => tools = tools.child(div().flex_none().h(px(1.0)).mx_1().my_1().bg(theme.border)),
                Some((t, ic, ..)) => {
                    if self.prefs.hidden_tools.iter().any(|k| k == t.key()) {
                        continue;
                    }
                    tools = tools.child(selectable(bare_icon_button(ic, gpui::ElementId::Name(format!("tool-{}", t.key()).into()), theme), self.tool == t, theme).tooltip(text_tooltip(t.tip(&self.prefs.keys))).flex_none().on_click(cx.listener(move |e, _, _, cx| {
                        e.set_tool(t, cx);
                        cx.notify();
                    })));
                }
            }
        }
        crate::ui::scroll::scrolls("tools-bar", tools)
    }

    /// Color targets offered for the current options.
    fn color_targets(&self, kind: Kind) -> Vec<(ColorTarget, &'static str)> {
        match (kind, self.group()) {
            (Kind::Outline | Kind::Balloon, _) => vec![(ColorTarget::Main, tr("Border")), (ColorTarget::Fill, tr("Fill"))],
            (Kind::Text, Group::TextBackground) => vec![(ColorTarget::Main, tr("Text")), (ColorTarget::Fill, tr("Background")), (ColorTarget::Outline, tr("Outline"))],
            (Kind::Text, _) => vec![(ColorTarget::Main, tr("Text")), (ColorTarget::Outline, tr("Outline")), (ColorTarget::Fill, tr("Background"))],
            (Kind::Effect, Group::Spotlight) => vec![(ColorTarget::Fill, tr("Dim Color"))],
            (Kind::Effect, Group::Magnify) => vec![(ColorTarget::Main, tr("Border"))],
            (Kind::Effect | Kind::Image | Kind::Emoji | Kind::Plain | Kind::CutOut, _) => vec![],
            _ => vec![(ColorTarget::Main, tr("Color"))],
        }
    }

    /// Options for the active tool, or for the selected shape(s).
    pub(super) fn props(&self, theme: &Theme, cx: &mut Context<Self>) -> gpui::AnyElement {
        let sel = self.primary().and_then(|i| self.doc.shapes.get(i));
        let style = sel.map(|s| s.style.clone()).unwrap_or_else(|| self.style().clone());
        let kind = sel.map(|s| kind_of_shape(&s.kind)).unwrap_or_else(|| kind_of_tool(self.tool));
        let group = self.group();
        let ent = cx.entity();
        let mut bar = div().flex().flex_wrap().items_center().gap_x_3().gap_y_1().px_3().py_1p5().min_h(px(44.0)).bg(theme.bg_alt).border_b_1().border_color(theme.border);
        let sep = || div().w(px(1.0)).h(px(22.0)).bg(theme.border);
        let label = |t: &'static str| div().text_xs().text_color(theme.text_muted).child(t);

        if let Some((a, b)) = self.crop_box {
            return bar
                .child(div().text_sm().child(format!("{} × {} px", (b.x - a.x).round(), (b.y - a.y).round())))
                .child(button("crop-ok", tr("Crop"), ButtonKind::Primary, theme).on_click(cx.listener(|e, _, _, cx| e.apply_crop(cx))))
                .child(button("crop-no", tr("Cancel"), ButtonKind::Normal, theme).on_click(cx.listener(|e, _, _, cx| {
                    e.crop_box = None;
                    cx.notify();
                })))
                .child(div().text_sm().text_color(theme.text_muted).child(tr("Drag the edges to adjust · Enter to crop · Esc to cancel")))
                .into_any_element();
        }
        if kind == Kind::Plain && sel.is_none() {
            let hint = match self.tool {
                Tool::Select => tr("Click a shape to select it · Ctrl+click or drag a box to select several · double-click text to edit"),
                Tool::Crop => tr("Drag to crop the image · Image → Remove Crop to undo"),
                Tool::Eyedropper => tr("Click the image to pick its color"),
                Tool::Eraser => tr("Drag over an area to paint it with the color under the starting point"),
                _ => "",
            };
            return bar.child(div().text_sm().text_color(theme.text_muted).child(hint)).into_any_element();
        }
        if self.sel.len() > 1 {
            bar = bar.child(div().text_xs().text_color(theme.text_muted).child(trn!("{n} Selected", "{n} Selected", self.sel.len())));
        }

        // Colors: target, palette, recent, custom, opacity.
        let targets = self.color_targets(kind);
        let target = if targets.iter().any(|(t, _)| *t == self.color_target) { self.color_target } else { targets.first().map(|t| t.0).unwrap_or(ColorTarget::Main) };
        if targets.len() > 1 {
            bar = bar.child(segmented(
                "color-target",
                &targets,
                &target,
                {
                    let ent = ent.clone();
                    move |v, cx| {
                        ent.update(cx, |e, cx| {
                            e.color_target = v;
                            cx.notify();
                        })
                    }
                },
                theme,
            ));
        }
        if !targets.is_empty() {
            let current = match target {
                ColorTarget::Main => style.stroke,
                ColorTarget::Fill => style.fill,
                ColorTarget::Outline => style.outline_color.unwrap_or(CRgba::BLACK),
            };
            bar = bar.child(self.swatches(current, target, theme, cx));
            let alpha = ((current.0[3] as f32 / 255.0) * 4.0).round() as u32;
            bar = bar.child(segmented(
                "opacity",
                &[(4u32, "100%"), (3, "75%"), (2, "50%"), (1, "25%")],
                &alpha.max(1),
                {
                    let ent = ent.clone();
                    move |v, cx| {
                        ent.update(cx, |e, cx| {
                            e.color_target = target;
                            e.set_opacity(v as f32 / 4.0, cx)
                        })
                    }
                },
                theme,
            ));
            bar = bar.child(sep());
        }

        let num = |id: &'static str, title: &'static str, shown: String, cx: &mut Context<Self>, f: fn(&mut Style, f32)| {
            div().flex().items_center().gap_1().child(label(title)).child(stepper(id, shown, 30.0, true, theme, cx, move |e: &mut Editor, d, shift, cx| {
                let step = if shift { 10.0 } else { 1.0 } * d as f32;
                e.apply(move |s| f(s, step), cx)
            }))
        };
        let has_width = matches!(kind, Kind::Outline | Kind::Line | Kind::Arrow | Kind::Path | Kind::Balloon) || group == Group::Magnify;
        if has_width {
            bar = bar.child(num("width", tr("Size"), format!("{}", style.width.round()), cx, |s, d| s.width = (s.width + d).clamp(0.0, 100.0)));
        }
        if matches!(kind, Kind::Outline | Kind::Line | Kind::Arrow) {
            let cur = if style.dashed && style.border_style == BorderStyle::Solid { BorderStyle::Dash } else { style.border_style };
            bar = bar.child(segmented(
                "border-style",
                &[
                    (BorderStyle::Solid, tr("Solid")),
                    (BorderStyle::Dash, tr("Dash")),
                    (BorderStyle::Dot, tr("Dot")),
                    (BorderStyle::DashDot, tr("Dash Dot")),
                    (BorderStyle::DashDotDot, tr("Dash Dot Dot")),
                ],
                &cur,
                {
                    let ent = ent.clone();
                    move |v, cx| {
                        ent.update(cx, |e, cx| {
                            e.apply(
                                move |s| {
                                    s.border_style = v;
                                    s.dashed = false;
                                },
                                cx,
                            )
                        })
                    }
                },
                theme,
            ));
        }
        let rounded = matches!(kind, Kind::Outline | Kind::Marker | Kind::Balloon) || matches!(group, Group::Blur | Group::Pixelate | Group::Magnify | Group::TextBackground);
        if rounded && !matches!(sel.map(|s| &s.kind), Some(ShapeKind::Ellipse)) && self.tool != Tool::Ellipse {
            bar = bar.child(num("radius", tr("Corner Radius"), format!("{}", style.corner_radius.round()), cx, |s, d| s.corner_radius = (s.corner_radius + d).clamp(0.0, 200.0)));
        }
        if matches!(kind, Kind::Line | Kind::Arrow) {
            let bent = sel.is_some_and(|s| s.bend_point().is_some());
            if kind == Kind::Arrow {
                let head = match sel.map(|s| &s.kind) {
                    Some(ShapeKind::Arrow { head, .. }) => *head,
                    _ => self.prefs.arrow_head,
                };
                bar = bar.child(segmented(
                    "head",
                    &[(ArrowHead::End, tr("End")), (ArrowHead::Start, tr("Start")), (ArrowHead::Both, tr("Both")), (ArrowHead::None, tr("None"))],
                    &head,
                    {
                        let ent = ent.clone();
                        move |h, cx| ent.update(cx, |e, cx| e.set_arrow_head(h, cx))
                    },
                    theme,
                ));
            }
            if kind == Kind::Arrow {
                bar = bar.child(segmented(
                    "arrow-style",
                    &[(ArrowStyle::Classic, tr("Classic")), (ArrowStyle::Triangle, tr("Triangle")), (ArrowStyle::Open, tr("Open")), (ArrowStyle::Tapered, tr("Tapered"))],
                    &style.arrow_style,
                    {
                        let ent = ent.clone();
                        move |s, cx| ent.update(cx, |e, cx| e.set_arrow_style(s, cx))
                    },
                    theme,
                ));
            }
            if sel.is_some() {
                bar = bar
                    .child(tool_button("freehand-arrow", tr("Curved (Drag the Center Handle to Bend)"), bent, theme).on_click(cx.listener(move |e, _, _, cx| e.set_curved(!bent, cx))));
            } else {
                bar = bar.child(label(tr("Drag the center handle to bend")));
            }
        }
        if matches!(kind, Kind::Text | Kind::Balloon) {
            let fam = style.font_family.clone();
            let fam_label = match fam.as_str() {
                "sans-serif" => tr("Sans Serif").to_string(),
                "serif" => tr("Serif").into(),
                "monospace" => tr("Monospace").into(),
                f => f.to_string(),
            };
            bar = bar.child(
                div()
                    .id("font-family")
                    .flex()
                    .items_center()
                    .gap_1()
                    .px_2()
                    .h(px(26.0))
                    .max_w(px(180.0))
                    .rounded_md()
                    .border_1()
                    .border_color(theme.border)
                    .cursor_pointer()
                    .text_sm()
                    .overflow_hidden()
                    .child(div().truncate().child(fam_label))
                    .child(icon("chevron-down", theme.text_muted, 12.0))
                    .on_click(cx.listener(|e, _, _, cx| {
                        e.load_fonts(cx);
                        e.menu = if e.menu == Some(Menu::Font) { None } else { Some(Menu::Font) };
                        cx.notify();
                    })),
            );
        }
        if kind == Kind::Emoji {
            let size = stepper("font", format!("{}", style.font_size.round()), 30.0, true, theme, cx, move |e: &mut Editor, d, shift, cx| {
                e.resize_stickers(if shift { 10.0 } else { 1.0 } * d as f32, cx)
            });
            bar = bar.child(div().flex().items_center().gap_1().child(label(tr("Sticker Size"))).child(size));
        }
        if matches!(kind, Kind::Text | Kind::Balloon | Kind::Step) {
            bar = bar.child(num("font", tr("Font Size"), format!("{}", style.font_size.round()), cx, |s, d| {
                s.font_size = (s.font_size + d).clamp(6.0, 400.0)
            }));
        }
        if matches!(kind, Kind::Text | Kind::Balloon) {
            let (bold, italic, underline) = (style.bold, style.italic, style.underline);
            bar = bar
                .child(tool_button("bold", tr("Bold"), bold, theme).on_click(cx.listener(move |e, _, _, cx| e.apply(move |s| s.bold = !bold, cx))))
                .child(tool_button("italic", tr("Italic"), italic, theme).on_click(cx.listener(move |e, _, _, cx| e.apply(move |s| s.italic = !italic, cx))))
                .child(text_toggle("underline", "U", tr("Underline"), underline, theme).on_click(cx.listener(move |e, _, _, cx| e.apply(move |s| s.underline = !underline, cx))))
                .child(segmented(
                    "align",
                    &[(TextAlign::Left, tr("Left")), (TextAlign::Center, tr("Center")), (TextAlign::Right, tr("Right"))],
                    &style.text_align,
                    {
                        let ent = ent.clone();
                        move |v, cx| ent.update(cx, |e, cx| e.apply(move |s| s.text_align = v, cx))
                    },
                    theme,
                ));
        }
        if kind == Kind::Balloon {
            bar = bar.child(segmented(
                "valign",
                &[(VAlign::Top, tr("Top")), (VAlign::Middle, tr("Middle")), (VAlign::Bottom, tr("Bottom"))],
                &style.text_valign,
                {
                    let ent = ent.clone();
                    move |v, cx| ent.update(cx, |e, cx| e.apply(move |s| s.text_valign = v, cx))
                },
                theme,
            ));
        }
        if kind == Kind::Text {
            let (bg, outline) = match sel.map(|s| &s.kind) {
                Some(ShapeKind::Text { background, outline, .. }) => (*background, *outline),
                _ => (self.tool == Tool::TextBackground, self.tool != Tool::TextBackground),
            };
            if outline {
                let w = style.outline_width.unwrap_or(style.font_size * 0.14);
                bar = bar.child(num("outline-width", tr("Outline"), format!("{}", w.round()), cx, |s, d| {
                    let w = s.outline_width.unwrap_or(s.font_size * 0.14);
                    s.outline_width = Some((w + d).clamp(0.0, 60.0).round());
                }));
            }
            if sel.is_some() {
                bar = bar
                    .child(tool_button("fill", tr("Text Background"), bg, theme).on_click(cx.listener(move |e, _, _, cx| e.set_text_flags(Some(!bg), None, cx))))
                    .child(tool_button("text-outline", tr("Text Outline"), outline, theme).on_click(cx.listener(move |e, _, _, cx| e.set_text_flags(None, Some(!outline), cx))));
            }
        }
        if kind == Kind::Cursor {
            let opts: Vec<(CursorType, &'static str)> = CursorType::all().iter().map(|c| (*c, cursor_label(*c))).collect();
            bar = bar.child(segmented(
                "cursor-type",
                &opts,
                &style.cursor_type,
                {
                    let ent = ent.clone();
                    move |v, cx| ent.update(cx, |e, cx| e.apply(move |s| s.cursor_type = v, cx))
                },
                theme,
            ));
        }
        if kind == Kind::Step {
            bar = bar
                .child(segmented(
                    "steps",
                    &[
                        (StepStyle::Number, "1 2 3"),
                        (StepStyle::UpperLetter, "A B C"),
                        (StepStyle::LowerLetter, "a b c"),
                        (StepStyle::UpperRoman, "I II III"),
                        (StepStyle::LowerRoman, "i ii iii"),
                    ],
                    &style.step_style,
                    {
                        let ent = ent.clone();
                        move |v, cx| ent.update(cx, |e, cx| e.apply(move |s| s.step_style = v, cx))
                    },
                    theme,
                ))
                .child(div().flex().items_center().gap_1().child(label(tr("Start At"))).child(stepper(
                    "step-start",
                    format!("{}", self.prefs.step_start),
                    30.0,
                    true,
                    theme,
                    cx,
                    |e: &mut Editor, d, shift, cx| {
                        let step = if shift { 10 } else { 1 } * d;
                        // Steps count from 1 (a 0 would show as 1, twice).
                        e.prefs.step_start = (e.prefs.step_start as i64 + step).clamp(1, 10_000) as u32;
                        if e.doc.shapes.iter().any(|s| matches!(s.kind, ShapeKind::Step { .. })) {
                            e.push_undo_coalesced("step-start");
                            e.renumber();
                            e.commit(cx);
                        }
                        cx.notify();
                    },
                )));
        }
        if kind == Kind::Effect {
            let (title, shown) = match group {
                Group::Blur => (tr("Blur Radius"), format!("{}", style.effect_strength.round())),
                Group::Pixelate => (tr("Pixel Size"), format!("{}", style.effect_strength.round())),
                Group::Magnify => (tr("Magnify"), format!("{}%", (style.effect_strength * 100.0).round())),
                _ => (tr("Dim"), format!("{}%", style.effect_strength.round())),
            };
            bar =
                bar.child(div().flex().items_center().gap_1().child(label(title)).child(stepper("strength", shown, 44.0, true, theme, cx, move |e: &mut Editor, d, shift, cx| {
                    e.apply_grouped(move |g, s| step_strength(g, s, d as f32, shift), cx)
                })));
        }
        if kind == Kind::Image {
            bar = bar.child(label(tr("Interpolation"))).child(segmented(
                "interp",
                &[(ImageFilter::Nearest, tr("Nearest")), (ImageFilter::Bilinear, tr("Bilinear")), (ImageFilter::Bicubic, tr("Bicubic"))],
                &style.image_filter,
                {
                    let ent = ent.clone();
                    move |v, cx| {
                        ent.update(cx, |e, cx| {
                            e.prefs.image_filter = v;
                            e.apply(move |s| s.image_filter = v, cx)
                        })
                    }
                },
                theme,
            ));
        }
        if kind == Kind::CutOut {
            bar = bar.child(self.cut_out_options(theme, cx));
        }
        if !matches!(kind, Kind::Marker | Kind::Plain | Kind::CutOut) && !matches!(group, Group::Blur | Group::Pixelate | Group::Spotlight | Group::Highlighter) {
            let shadow = style.shadow;
            bar = bar
                .child(sep())
                .child(tool_button("shadow", tr("Drop Shadow"), shadow, theme).on_click(cx.listener(move |e, _, _, cx| e.apply(move |s| s.shadow = !shadow, cx))))
                .child(icon_button("chevron-down", tr("Shadow Options…"), theme).on_click(cx.listener(|e, _, _, cx| {
                    e.menu = if e.menu == Some(Menu::Shadow) { None } else { Some(Menu::Shadow) };
                    cx.notify();
                })));
        }
        bar.into_any_element()
    }

    /// Palette, recent colors, "no fill" and the custom color button.
    fn swatches(&self, current: CRgba, target: ColorTarget, theme: &Theme, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let mut sw = div().flex().items_center().gap_1();
        if target == ColorTarget::Fill {
            // Balloons and text backgrounds always have one: white, or what stands out.
            let always_filled = matches!(self.group(), Group::Balloon | Group::TextBackground);
            sw = sw.child(
                div()
                    .id("sw-none")
                    .size(px(20.0))
                    .rounded_full()
                    .border_2()
                    .border_color(if current.0[3] == 0 { theme.accent } else { theme.border })
                    .cursor_pointer()
                    .tooltip(crate::ui::widgets::tooltip_text(if always_filled { tr("Automatic") } else { tr("No Fill") }))
                    .child(div().size_full().flex().items_center().justify_center().text_xs().text_color(if always_filled { theme.text } else { theme.danger }).child(if always_filled { "A" } else { "⌀" }))
                    .on_click(cx.listener(move |e, _, _, cx| {
                        e.color_target = target;
                        e.set_color(CRgba::TRANSPARENT, cx)
                    })),
            );
        }
        let recent: Vec<u32> =
            self.prefs.recent_colors.iter().map(|c| (c.0[0] as u32) << 16 | (c.0[1] as u32) << 8 | c.0[2] as u32).filter(|c| !PALETTE.contains(c)).take(4).collect();
        for (i, &col) in PALETTE.iter().chain(recent.iter()).enumerate() {
            let is_sel = current.0[3] > 0 && current.0[..3] == c(col, 255).0[..3];
            if i == PALETTE.len() {
                sw = sw.child(div().w(px(1.0)).h(px(16.0)).bg(theme.border));
            }
            sw = sw.child(
                color_swatch(
                    gpui::ElementId::Name(format!("sw-{i}-{col:06x}").into()),
                    gpui::rgb(col),
                    20.0,
                    true,
                    if is_sel { theme.accent } else { with_alpha(theme.border, 0.8) },
                )
                .on_click(cx.listener(move |e, _, _, cx| {
                    e.color_target = target;
                    let a = if target == ColorTarget::Fill && e.group() == Group::Shapes { 110 } else { 255 };
                    e.set_color(c(col, a), cx)
                })),
            );
        }
        sw.child(
            div()
                .id("sw-custom")
                .flex()
                .items_center()
                .gap_1()
                .px_1p5()
                .h(px(24.0))
                .rounded_md()
                .border_1()
                .border_color(theme.border)
                .cursor_pointer()
                .tooltip(crate::ui::widgets::tooltip_text(tr("Custom Color…")))
                .child(div().size(px(14.0)).rounded_sm().bg(from_core(current)).border_1().border_color(theme.border))
                .child(icon("chevron-down", theme.text_muted, 12.0))
                .on_click(cx.listener(move |e, _, _, cx| {
                    e.color_target = target;
                    e.menu = if e.menu == Some(Menu::Color) { None } else { Some(Menu::Color) };
                    cx.notify();
                })),
        )
    }

    /// Cut Out tool options (ShareX: effect type, effect size, background color).
    fn cut_out_options(&self, theme: &Theme, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        use captare_image::ops::CutOutEffect as E;
        let ent = cx.entity();
        let bg = self.prefs.cut_background;
        let bg_opts: [(u32, &str, CRgba); 3] = [(0, tr("Transparent"), CRgba::TRANSPARENT), (1, tr("White"), CRgba::WHITE), (2, tr("Black"), CRgba::BLACK)];
        let cur_bg = bg_opts.iter().find(|o| o.2 == bg).map(|o| o.0).unwrap_or(0);
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_2()
            .child(segmented(
                "cut-effect",
                &[(E::None, tr("Straight")), (E::ZigZag, tr("Zig Zag")), (E::TornEdge, tr("Torn Edge")), (E::Wave, tr("Wave"))],
                &self.prefs.cut_effect,
                {
                    let ent = ent.clone();
                    move |v, cx| {
                        ent.update(cx, |e, cx| {
                            e.prefs.cut_effect = v;
                            cx.notify();
                        })
                    }
                },
                theme,
            ))
            .child(div().text_xs().text_color(theme.text_muted).child(tr("Edge Size")))
            .child(stepper("cut-size", format!("{}", self.prefs.cut_size), 30.0, true, theme, cx, |e: &mut Editor, d, shift, cx| {
                e.prefs.cut_size = (e.prefs.cut_size as i64 + d * if shift { 10 } else { 1 }).clamp(1, 256) as u32;
                cx.notify();
            }))
            .child(div().text_xs().text_color(theme.text_muted).child(tr("Background")))
            .child(segmented(
                "cut-bg",
                &bg_opts.map(|o| (o.0, o.1)),
                &cur_bg,
                move |v, cx| {
                    ent.update(cx, |e, cx| {
                        e.prefs.cut_background = bg_opts[v as usize].2;
                        cx.notify();
                    })
                },
                theme,
            ))
    }
}

/// A small toggle button showing a letter (for options without an icon).
fn text_toggle(id: &'static str, text: &'static str, tip: &'static str, on: bool, theme: &Theme) -> gpui::Stateful<gpui::Div> {
    let hover = theme.surface_hover;
    div()
        .id(id)
        .size(px(30.0))
        .flex()
        .items_center()
        .justify_center()
        .rounded_md()
        .cursor_pointer()
        .text_sm()
        .underline()
        .when(on, |d| d.bg(theme.accent).text_color(theme.accent_text))
        .when(!on, |d| d.text_color(theme.text).hover(move |s| s.bg(hover)))
        .tooltip(crate::ui::widgets::tooltip_text(tip))
        .child(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_kind_has_its_own_strength_range() {
        let step = |g: Group, from: f32, d: f32, shift: bool| {
            let mut s = Style { effect_strength: from, ..Default::default() };
            step_strength(g, &mut s, d, shift);
            s.effect_strength
        };
        // A blur and a lens stepped together.
        assert_eq!((step(Group::Blur, 40.0, 1.0, false), step(Group::Magnify, 2.0, 1.0, false)), (41.0, 3.0));
        assert_eq!((step(Group::Pixelate, 15.0, 1.0, true), step(Group::Magnify, 10.0, 1.0, true)), (25.0, 10.0));
        assert_eq!(step(Group::Spotlight, 60.0, -1.0, false), 55.0);
        assert_eq!(step(Group::Shapes, 10.0, 1.0, false), 10.0, "no strength of its own");
    }
}
