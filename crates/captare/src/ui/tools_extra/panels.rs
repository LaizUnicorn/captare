//! Tool-specific panels: watermark, beautifier, comparer, icon, metadata, trimmer.

use super::*;

impl ExtraView {
    pub(super) fn watermark_ui(&mut self, t: &Theme, window: &mut Window, cx: &mut Context<Self>) -> gpui::AnyElement {
        let (edited, field) = edited_text_field(ElementId::Name("wm-text".into()), &self.wm_text, tr("Watermark Text").into(), window, cx);
        if let Some(now) = edited {
            self.wm_text = now;
            self.refresh_preview(cx);
        }
        let ent = cx.entity();
        let e2 = ent.clone();
        let mut colors = div().flex().gap_1();
        for (i, (c, name)) in WM_COLORS.iter().enumerate() {
            let sel = i == self.wm_color;
            colors = colors.child(
                color_swatch(ElementId::Name(format!("wmc-{i}").into()), gpui::rgb(*c), 22.0, true, if sel { t.accent } else { t.border }).tooltip(tooltip_text(tr(name))).on_click(
                    cx.listener(move |v, _, _, cx| {
                        v.wm_color = i;
                        v.refresh_preview(cx);
                        cx.notify();
                    }),
                ),
            );
        }
        let side = self
            .side_panel(t)
            .child(self.files_header(tr("Add Images…"), t, cx))
            .child(self.file_list(false, t, cx))
            .child(
                card(Some(tr("Watermark")), t)
                    .child(segmented(
                        "wm-kind",
                        &[(false, tr("Text")), (true, tr("Image"))],
                        &self.wm_use_image,
                        move |b, cx| {
                            ent.update(cx, |v, cx| {
                                v.wm_use_image = b;
                                v.refresh_preview(cx);
                                cx.notify();
                            })
                        },
                        t,
                    ).self_start())
                    .when(!self.wm_use_image, |d| {
                        d.child(field).child(Self::stepper("wms", tr("Size"), self.wm_size, (6, 400, 2), |v, n| v.wm_size = n, t, cx)).child(row(tr("Color"), None, colors, t))
                    })
                    .when(self.wm_use_image, |d| {
                        let label = self.wm_image.as_ref().and_then(|p| p.file_name()).map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| tr("No image chosen").into());
                        d.child(
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .child(button("wm-img", tr("Choose Image…"), ButtonKind::Normal, t).on_click(cx.listener(|v, _, _, cx| v.pick(Pick::WatermarkImage, cx))))
                                .child(div().flex_1().min_w_0().truncate().text_sm().text_color(t.text_muted).child(label)),
                        )
                    })
                    .child(Self::stepper("wmo", tr("Opacity (%)"), self.wm_opacity, (5, 100, 5), |v, n| v.wm_opacity = n, t, cx))
                    .child(Self::stepper("wmm", tr("Margin (px)"), self.wm_margin, (0, 500, 2), |v, n| v.wm_margin = n, t, cx))
                    .child(row(tr("Position"), None, anchor_grid(self.wm_anchor, e2, t), t)),
            )
            .child(card(None, t).child(self.output_row(t, cx)))
            .child(self.run_button("run", tr("Apply to All"), t, cx, |v, cx| v.run_batch(cx)));
        div().size_full().flex().child(div().flex_1().min_w_0().p_3().child(preview_box(self.preview.clone(), tr("Add images to see a preview"), t))).child(crate::ui::scroll::scrolls("side-bar", side)).into_any_element()
    }

    pub(super) fn beautifier_ui(&mut self, t: &Theme, cx: &mut Context<Self>) -> gpui::AnyElement {
        let mut presets = div().flex().flex_wrap().gap_2();
        for (i, (name, from, to)) in BG_PRESETS.iter().enumerate() {
            let sel = self.bt.background == Backdrop::Gradient && i == self.bt.preset;
            presets = presets.child(
                div()
                    .id(ElementId::Name(format!("bg-{i}").into()))
                    .w(px(56.0))
                    .h(px(36.0))
                    .rounded_md()
                    .bg(gpui::linear_gradient(135.0, gpui::linear_color_stop(hsla(gpui::rgb(*from)), 0.0), gpui::linear_color_stop(hsla(gpui::rgb(*to)), 1.0)))
                    .border_2()
                    .border_color(if sel { t.accent } else { with_alpha(t.border, 0.0) })
                    .cursor_pointer()
                    .tooltip(tooltip_text(tr(name)))
                    .on_click(cx.listener(move |v, _, _, cx| {
                        (v.bt.preset, v.bt.background) = (i, Backdrop::Gradient);
                        v.refresh_preview(cx);
                        cx.notify();
                    })),
            );
        }
        let own = self.bt.background == Backdrop::Image;
        let clear = self.bt.background == Backdrop::Transparent;
        let backdrops = div()
            .flex()
            .flex_wrap()
            .gap_2()
            .pt_2()
            .child(
                icon_text_button("bg-image", "image", tr("Your Image…"), if own { ButtonKind::Primary } else { ButtonKind::Normal }, t)
                    .when_some(self.bt.image.as_ref(), |b, p| b.tooltip(text_tooltip(p.display().to_string())))
                    .on_click(cx.listener(|v, _, _, cx| {
                        // The one chosen before first; the button again picks another.
                        if v.bt.background != Backdrop::Image && v.bt.image.as_ref().is_some_and(|p| p.is_file()) {
                            v.bt.background = Backdrop::Image;
                            v.refresh_preview(cx);
                            cx.notify();
                        } else {
                            v.pick(Pick::Backdrop, cx);
                        }
                    })),
            )
            .child(button("bg-none", tr("Transparent"), if clear { ButtonKind::Primary } else { ButtonKind::Normal }, t).on_click(cx.listener(|v, _, _, cx| {
                v.bt.background = Backdrop::Transparent;
                v.refresh_preview(cx);
                cx.notify();
            })));
        let ratios: Vec<(Option<(u32, u32)>, &'static str)> = RATIOS.iter().map(|(r, n)| (*r, tr(n))).collect();
        let ent = cx.entity();
        let ratio = segmented(
            "bt-ratio",
            &ratios,
            &self.bt.ratio,
            move |r, cx| {
                ent.update(cx, |v, cx| {
                    v.bt.ratio = r;
                    v.refresh_preview(cx);
                    cx.notify();
                })
            },
            t,
        );
        let has = self.source.is_some();
        let side = self
            .side_panel(t)
            .child(icon_text_button("pick", "image", tr("Choose Image…"), ButtonKind::Normal, t).on_click(cx.listener(|v, _, _, cx| v.pick(Pick::Single, cx))))
            .child(card(Some(tr("Background")), t).child(presets).child(backdrops))
            .child(card(Some(tr("Proportions")), t).child(ratio))
            .child(
                card(Some(tr("Frame")), t)
                    .child(Self::stepper("pad", tr("Padding (px)"), self.bt.padding, (0, 400, 8), |v, n| v.bt.padding = n, t, cx))
                    .child(Self::stepper("inset", tr("Inner Padding (px)"), self.bt.inset, (0, 200, 4), |v, n| v.bt.inset = n, t, cx))
                    .child(self.toggle_row("smart", tr("Even Out the Edges"), self.bt.smart, |v, b| v.bt.smart = b, t, cx))
                    .child(Self::stepper("rad", tr("Corner Radius"), self.bt.radius, (0, 100, 2), |v, n| v.bt.radius = n, t, cx))
                    .child(self.toggle_row("shadow", tr("Drop Shadow"), self.bt.shadow, |v, b| v.bt.shadow = b, t, cx)),
            )
            .child(div().flex().flex_wrap().gap_2().when(has, |d| {
                d.child(icon_text_button("copy", "copy", tr("Copy"), ButtonKind::Normal, t).on_click(cx.listener(|v, _, _, cx| v.copy_result(cx))))
                    .child(icon_text_button("upload", "upload", tr("Upload"), ButtonKind::Normal, t).when(crate::state::AppState::config(cx).upload.off(), |b| b.opacity(0.4)).on_click(cx.listener(|v, _, _, cx| v.upload_result(cx))))
                    .child(icon_text_button("save", "save", tr("Save…"), ButtonKind::Primary, t).on_click(cx.listener(|v, _, _, cx| v.save_result(cx))))
            }));
        div().size_full().flex().child(div().flex_1().min_w_0().p_3().child(preview_box(self.preview.clone(), tr("Choose an image to beautify"), t))).child(crate::ui::scroll::scrolls("side-bar", side)).into_any_element()
    }

    pub(super) fn comparer_ui(&mut self, t: &Theme, cx: &mut Context<Self>) -> gpui::AnyElement {
        let ent = cx.entity();
        let names: Vec<String> =
            self.cmp_paths.iter().map(|p| p.as_ref().and_then(|p| p.file_name()).map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "-".into())).collect();
        let dims: Vec<String> = self.cmp.iter().map(|i| i.as_ref().map(|i| format!("{} × {}", i.width(), i.height())).unwrap_or_default()).collect();
        let header = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_2()
            .child(button("pa", tr("Image A…"), ButtonKind::Normal, t).on_click(cx.listener(|v, _, _, cx| v.pick(Pick::Compare(0), cx))))
            .child(div().text_sm().max_w(px(160.0)).truncate().child(format!("{} {}", names[0], dims[0])))
            .child(button("pb", tr("Image B…"), ButtonKind::Normal, t).on_click(cx.listener(|v, _, _, cx| v.pick(Pick::Compare(1), cx))))
            .child(div().text_sm().max_w(px(160.0)).truncate().child(format!("{} {}", names[1], dims[1])))
            .child(div().flex_1())
            .children(self.diff_pct.map(|p| badge(trf!("{percent}% of pixels differ", percent = if p > 0.0 && p < 0.01 { "<0.01".to_string() } else { format!("{p:.2}") }), if p == 0.0 { t.success } else { t.warning })))
            .child(segmented(
                "cmode",
                &[(CompareMode::SideBySide, tr("Side by Side")), (CompareMode::Slider, tr("Slider")), (CompareMode::Difference, tr("Difference"))],
                &self.cmp_mode,
                move |m, cx| {
                    ent.update(cx, |v, cx| {
                        v.cmp_mode = m;
                        cx.notify();
                    })
                },
                t,
            ).self_start());
        let view: gpui::AnyElement = match self.cmp_mode {
            CompareMode::SideBySide => div()
                .size_full()
                .flex()
                .gap_2()
                .child(div().flex_1().min_w_0().child(preview_box(self.cmp_render[0].clone(), tr("Choose Image A"), t)))
                .child(div().flex_1().min_w_0().child(preview_box(self.cmp_render[1].clone(), tr("Choose Image B"), t)))
                .into_any_element(),
            CompareMode::Difference => preview_box(self.diff.clone(), tr("Choose two images to compare"), t),
            CompareMode::Slider => {
                let (a, b) = (self.cmp_render[0].clone(), self.cmp_render[1].clone());
                let split = self.split;
                let accent = t.accent;
                let measure = cx.entity();
                div()
                    .id("slider")
                    .size_full()
                    .relative()
                    .cursor(gpui::CursorStyle::ResizeLeftRight)
                    .on_mouse_down(MouseButton::Left, cx.listener(|v, ev: &MouseDownEvent, _, cx| v.set_split(ev.position.x, cx)))
                    .on_mouse_move(cx.listener(|v, ev: &MouseMoveEvent, _, cx| {
                        if ev.pressed_button == Some(MouseButton::Left) {
                            v.set_split(ev.position.x, cx)
                        }
                    }))
                    .child(
                        canvas(
                            |_, _, _| {},
                            move |bnd, _, w, _| {
                                // Both images are fitted into the same rect (A's aspect), A on the
                                // left of the split, B on the right.
                                let base = a.clone().or(b.clone());
                                let Some(base) = base else { return };
                                let (iw, ih) = img_size(&base);
                                let r = fit(bnd, iw, ih);
                                let sx = r.origin.x + r.size.width * split;
                                let left = Bounds::from_corners(r.origin, point(sx, r.origin.y + r.size.height));
                                let right = Bounds::from_corners(point(sx, r.origin.y), point(r.origin.x + r.size.width, r.origin.y + r.size.height));
                                if let Some(a) = a.clone() {
                                    let _ = w.paint_image(left, r, Default::default(), 0.0, a, 0, false);
                                }
                                if let Some(b) = b.clone() {
                                    let _ = w.paint_image(right, r, Default::default(), 0.0, b, 0, false);
                                }
                                w.paint_quad(fill(Bounds::new(point(sx - px(1.0), r.origin.y), size(px(2.0), r.size.height)), accent));
                            },
                        )
                        .size_full(),
                    )
                    .child(
                        canvas(
                            move |bnd, _, cx| {
                                measure.update(cx, |v, _| v.cmp_bounds = bnd);
                            },
                            |_, _, _, _| {},
                        )
                        .absolute()
                        .top_0()
                        .left_0()
                        .size_full(),
                    )
                    .when(a_or_b_missing(&self.cmp_render), |d| {
                        d.child(
                            div()
                                .absolute()
                                .top_0()
                                .left_0()
                                .size_full()
                                .flex()
                                .items_center()
                                .justify_center()
                                .text_sm()
                                .text_color(t.text_muted)
                                .child(tr("Choose image A and image B")),
                        )
                    })
                    .into_any_element()
            }
        };
        div().size_full().flex().flex_col().gap_3().child(header).child(div().flex_1().min_h_0().child(view)).into_any_element()
    }

    pub(super) fn set_split(&mut self, x: Pixels, cx: &mut Context<Self>) {
        let b = self.cmp_bounds;
        let Some(base) = self.cmp_render[0].clone().or(self.cmp_render[1].clone()) else {
            return;
        };
        let (iw, ih) = img_size(&base);
        let r = fit(b, iw, ih);
        let w = f32::from(r.size.width);
        if w > 0.0 {
            self.split = ((f32::from(x - r.origin.x)) / w).clamp(0.0, 1.0);
            cx.notify();
        }
    }

    pub(super) fn icon_ui(&mut self, t: &Theme, cx: &mut Context<Self>) -> gpui::AnyElement {
        let mut sizes = div().flex().flex_wrap().gap_2();
        for s in [16u32, 24, 32, 48, 64, 128, 256] {
            let on = self.ico_sizes.contains(&s);
            sizes = sizes.child(button(ElementId::Name(format!("ico-{s}").into()), format!("{s} px"), if on { ButtonKind::Primary } else { ButtonKind::Normal }, t).on_click(
                cx.listener(move |v, _, _, cx| {
                    if let Some(i) = v.ico_sizes.iter().position(|x| *x == s) {
                        v.ico_sizes.remove(i);
                    } else {
                        v.ico_sizes.push(s);
                    }
                    cx.notify();
                }),
            ));
        }
        let name = self.files.first().map(|p| p.display().to_string()).unwrap_or_else(|| tr("No image chosen").into());
        div()
            .size_full()
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(icon_text_button("pick", "image", tr("Choose Image…"), ButtonKind::Normal, t).on_click(cx.listener(|v, _, _, cx| v.pick(Pick::Single, cx))))
                    .child(div().flex_1().min_w_0().truncate().text_sm().text_color(t.text_muted).child(name)),
            )
            .child(div().h(px(180.0)).child(preview_box(self.preview.clone(), tr("Choose a PNG (ideally square, 256 px or larger)"), t)))
            .child(card(Some(tr("Sizes in the Icon")), t).child(sizes))
            .child(self.run_button("run", tr("Create Icon…"), t, cx, |v, cx| v.make_icon(cx)))
            .into_any_element()
    }

    pub(super) fn metadata_ui(&mut self, t: &Theme, cx: &mut Context<Self>) -> gpui::AnyElement {
        let mut table = div().id("meta").flex().flex_col().flex_1().min_h_0().rounded_md().border_1().border_color(t.border).bg(t.surface);
        for (i, (k, v)) in self.meta.iter().enumerate() {
            table = table.child(
                div()
                    .flex()
                    .gap_3()
                    .px_3()
                    .py_1()
                    .when(i % 2 == 1, |d| d.bg(t.bg_alt))
                    .child(div().w(px(200.0)).flex_none().text_xs().text_color(t.text_muted).child(k.clone()))
                    .child(div().flex_1().min_w_0().text_sm().child(crate::ui::tools::breakable(v))),
            );
        }
        let all = self.meta.iter().map(|(k, v)| format!("{k}: {v}")).collect::<Vec<_>>().join("\n");
        div()
            .size_full()
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .child(icon_text_button("pick", "image", tr("Choose Image…"), ButtonKind::Normal, t).on_click(cx.listener(|v, _, _, cx| v.pick(Pick::Single, cx))))
                    .when(!self.meta.is_empty(), |d| {
                        d.child(icon_text_button("copy", "copy", tr("Copy All"), ButtonKind::Normal, t).on_click(move |_, _, cx| {
                            let s = all.clone();
                            cx.background_spawn(async move { crate::trail::failed("cannot copy the text", captare_capture::clipboard::set_text(s)) }).detach();
                        }))
                        .child(icon_text_button("strip", "trash", tr("Save a Copy Without Metadata"), ButtonKind::Primary, t).on_click(cx.listener(|v, _, _, cx| v.strip_single(cx))))
                    }),
            )
            .child(if self.meta.is_empty() {
                div().flex_1().child(muted(tr("Choose an image to see its EXIF, PNG text and file information."), t)).into_any_element()
            } else {
                crate::ui::scroll::scrolls("meta-bar", table).into_any_element()
            })
            .into_any_element()
    }

    pub(super) fn trimmer_ui(&mut self, t: &Theme, cx: &mut Context<Self>) -> gpui::AnyElement {
        let name = self.files.first().map(|p| p.display().to_string()).unwrap_or_else(|| tr("No video chosen").into());
        let dur = self.video.as_ref().map(|v| v.duration_secs).unwrap_or(0.0);
        let info =
            self.video.as_ref().map(|v| trf!("{width} × {height} · {fps} fps · {codec} · {duration}", width = v.width, height = v.height, fps = format!("{:.2}", v.fps), codec = v.codec, duration = captare_tools::video::format_timestamp(v.duration_secs)));
        let time_ctrl = |which: usize, label: &'static str, value: f64, t: &Theme, cx: &mut Context<Self>| {
            let mut d = div().flex().flex_wrap().items_center().gap_1().child(div().min_w(px(44.0)).text_sm().child(label));
            for (step, lbl) in [(-10.0, "−10s"), (-1.0, "−1s"), (-0.1, "−0.1"), (0.1, "+0.1"), (1.0, "+1s"), (10.0, "+10s")] {
                d = d.child(button(ElementId::Name(format!("t{which}-{lbl}").into()), lbl, ButtonKind::Normal, t).on_click(cx.listener(move |v, _, _, cx| {
                    let dur = v.video.as_ref().map(|i| i.duration_secs).unwrap_or(0.0);
                    if which == 0 {
                        v.t_start = (v.t_start + step).clamp(0.0, (v.t_end - 0.1).max(0.0));
                    } else {
                        v.t_end = (v.t_end + step).clamp((v.t_start + 0.1).min(dur), dur);
                    }
                    v.refresh_frames(cx);
                    cx.notify();
                })));
            }
            d.child(div().ml_2().text_sm().font_family(crate::theme::mono_font()).child(captare_tools::video::format_timestamp(value)))
        };
        let start_ctrl = time_ctrl(0, tr("Start"), self.t_start, t, cx);
        let end_ctrl = time_ctrl(1, tr("End"), self.t_end, t, cx);
        let ent = cx.entity();
        let frac = |x: f64| {
            if dur > 0.0 { (x / dur).clamp(0.0, 1.0) as f32 } else { 0.0 }
        };
        let bar =
            div().h(px(8.0)).w_full().rounded_full().bg(t.border).relative().child(
                div().absolute().top_0().h_full().rounded_full().bg(t.accent).left(gpui::relative(frac(self.t_start))).w(gpui::relative(frac(self.t_end) - frac(self.t_start))),
            );
        div()
            .size_full()
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(icon_text_button("pick", "video", tr("Choose Video…"), ButtonKind::Normal, t).on_click(cx.listener(|v, _, _, cx| v.pick(Pick::Video, cx))))
                    .child(div().flex_1().min_w_0().truncate().text_sm().text_color(t.text_muted).child(name)),
            )
            .children(info.map(|i| muted(i, t)))
            .child(
                div()
                    .flex()
                    .gap_2()
                    .h(px(170.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(div().text_xs().text_color(t.text_muted).child(tr("Start Frame")))
                            .child(div().flex_1().child(preview_box(self.frames[0].clone(), "-", t))),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(div().text_xs().text_color(t.text_muted).child(tr("End Frame")))
                            .child(div().flex_1().child(preview_box(self.frames[1].clone(), "-", t))),
                    ),
            )
            .child(bar)
            .child(card(None, t).child(start_ctrl).child(end_ctrl).child(row(
                tr("Method"),
                Some(tr("Copying is instant and lossless but cuts on keyframes; re-encoding is frame-accurate.")),
                segmented(
                    "method",
                    &[(true, tr("Copy Streams (Fast)")), (false, tr("Re-encode"))],
                    &self.copy_streams,
                    move |b, cx| {
                        ent.update(cx, |v, cx| {
                            v.copy_streams = b;
                            cx.notify();
                        })
                    },
                    t,
                ),
                t,
            )))
            .child(self.run_button("run", tr("Trim"), t, cx, |v, cx| v.trim(cx)))
            .into_any_element()
    }
}

fn a_or_b_missing(r: &[Option<Arc<RenderImage>>; 2]) -> bool {
    r[0].is_none() && r[1].is_none()
}

fn anchor_grid(cur: Anchor, ent: gpui::Entity<ExtraView>, t: &Theme) -> gpui::Div {
    use Anchor::*;
    let mut grid = div().flex().flex_col().gap(px(2.0));
    for line in [[TopLeft, Top, TopRight], [Left, Center, Right], [BottomLeft, Bottom, BottomRight]] {
        let mut r = div().flex().gap(px(2.0));
        for a in line {
            let sel = a == cur;
            let ent = ent.clone();
            r = r.child(
                div()
                    .id(ElementId::Name(format!("anchor-{a:?}").into()))
                    .size(px(22.0))
                    .rounded_sm()
                    .border_1()
                    .border_color(t.border)
                    .bg(if sel { t.accent } else { t.surface })
                    .cursor_pointer()
                    .on_click(move |_, _, cx| {
                        ent.update(cx, |v, cx| {
                            v.wm_anchor = a;
                            v.refresh_preview(cx);
                            cx.notify();
                        })
                    }),
            );
        }
        grid = grid.child(r);
    }
    grid
}
