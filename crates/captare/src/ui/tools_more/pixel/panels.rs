//! Pixel editor chrome: tool bar, options bar, colour side panel and dialogs.

use super::draw::{self, Anchor, Color, FillMode, hex, parse_hex};
use super::*;

impl PixelEditor {
    pub(super) fn tools_bar(&self, t: &Theme, cx: &mut Context<Self>) -> gpui::Div {
        let has = self.canvas.is_some();
        let mut tools = div().flex().items_center().gap_1();
        for &(id, ic, tip, _) in Tool::ALL {
            tools = tools.child(tool_button(ic, tr(tip), self.tool == id, t).on_click(cx.listener(move |v, _, _, cx| {
                v.set_tool(id);
                cx.notify();
            })));
        }
        div()
            .flex()
            .flex_none()
            .flex_wrap()
            .items_center()
            .gap_1()
            .px_3()
            .py_2()
            .border_b_1()
            .border_color(t.border)
            .child(icon_text_button("new", "plus", tr("New…"), ButtonKind::Normal, t).on_click(cx.listener(|v, _, _, cx| {
                v.show_new = !v.show_new;
                cx.notify();
            })))
            .child(icon_text_button("open", "folder", tr("Open…"), ButtonKind::Normal, t).on_click(cx.listener(|v, _, w, cx| v.replacing(w, cx, |v, cx| v.pick(cx)))))
            .when(has, |d| {
                d.child(div().w(px(8.0)))
                    .child(tools)
                    .child(div().w(px(8.0)))
                    .child(icon_button("undo", tr("Undo (Ctrl+Z)"), t).on_click(cx.listener(|v, _, _, cx| {
                        v.do_undo();
                        cx.notify();
                    })))
                    .child(icon_button("redo", tr("Redo (Ctrl+Y)"), t).on_click(cx.listener(|v, _, _, cx| {
                        v.do_redo();
                        cx.notify();
                    })))
                    .child(div().w(px(8.0)))
                    .child(icon_button("zoom-out", tr("Zoom Out (−)"), t).on_click(cx.listener(|v, _, _, cx| {
                        v.zoom_step(false);
                        cx.notify();
                    })))
                    .child(div().w(px(44.0)).text_center().text_sm().child(format!("{}×", self.zoom)))
                    .child(icon_button("zoom-in", tr("Zoom In (+)"), t).on_click(cx.listener(|v, _, _, cx| {
                        v.zoom_step(true);
                        cx.notify();
                    })))
                    .child(icon_button("fit", tr("Fit (0)"), t).on_click(cx.listener(|v, _, _, cx| {
                        v.fit_zoom();
                        cx.notify();
                    })))
                    .child(tool_button("grid", tr("Pixel Grid (#)"), self.grid, t).on_click(cx.listener(|v, _, _, cx| {
                        v.grid = !v.grid;
                        cx.notify();
                    })))
            })
            .child(div().flex_1())
            .when(has, |d| {
                d.child(icon_button("edit", tr("Open in Image Editor"), t).on_click(cx.listener(|v, _, _, cx| v.open_in_editor(cx))))
                    .child(icon_button("copy", tr("Copy (Ctrl+C)"), t).on_click(cx.listener(|v, _, _, cx| v.copy(cx))))
                    .child(icon_button("save", tr("Save (Ctrl+S)"), t).on_click(cx.listener(|v, _, _, cx| v.save(cx))))
                    .child(icon_text_button("export", "upload", tr("Export PNG…"), ButtonKind::Primary, t).on_click(cx.listener(|v, _, _, cx| v.export(cx))))
            })
    }

    /// Tool options and canvas operations.
    pub(super) fn options_bar(&self, t: &Theme, cx: &mut Context<Self>) -> gpui::Div {
        let ent = cx.entity();
        let label = |s: &'static str| div().text_xs().text_color(t.text_muted).child(s);
        let sep = || div().w(px(1.0)).h(px(20.0)).bg(t.border);
        let mut bar = div().flex().flex_none().flex_wrap().items_center().gap_2().px_3().py_1p5().bg(t.bg_alt).border_b_1().border_color(t.border);
        if self.tool.uses_brush() {
            bar = bar.child(label(tr("Brush"))).child(stepper("brush", format!("{} px", self.brush), 40.0, true, t, cx, |v: &mut PixelEditor, d, _, cx| {
                v.brush = (v.brush as i64 + d).clamp(1, 16) as u32;
                cx.notify();
            }));
        }
        if matches!(self.tool, Tool::Rect | Tool::Ellipse) {
            bar = bar.child(segmented(
                "filled",
                &[(false, tr("Outline")), (true, tr("Filled"))],
                &self.filled,
                {
                    let ent = ent.clone();
                    move |b, cx| {
                        ent.update(cx, |v, cx| {
                            v.filled = b;
                            cx.notify();
                        })
                    }
                },
                t,
            ));
        }
        if self.tool == Tool::Fill {
            bar = bar
                .child(segmented(
                    "fill-mode",
                    &[(FillMode::Contiguous, tr("Contiguous")), (FillMode::Global, tr("Global (Replace Color)"))],
                    &self.fill_mode,
                    {
                        let ent = ent.clone();
                        move |m, cx| {
                            ent.update(cx, |v, cx| {
                                v.fill_mode = m;
                                cx.notify();
                            })
                        }
                    },
                    t,
                ))
                .child(label(tr("Tolerance")))
                .child(stepper("tol", format!("{}", self.tolerance), 32.0, true, t, cx, |v: &mut PixelEditor, d, shift, cx| {
                    v.tolerance = (v.tolerance as i64 + d * if shift { 10 } else { 1 }).clamp(0, 255) as u8;
                    cx.notify();
                }));
        }
        if self.tool == Tool::Select {
            bar = bar
                .child(button("sel-copy", tr("Copy"), ButtonKind::Normal, t).on_click(cx.listener(|v, _, _, cx| v.copy(cx))))
                .child(button("sel-paste", tr("Paste"), ButtonKind::Normal, t).on_click(cx.listener(|v, _, _, cx| v.paste(cx))))
                .child(button("sel-del", tr("Delete"), ButtonKind::Normal, t).on_click(cx.listener(|v, _, _, cx| {
                    v.delete_selection();
                    cx.notify();
                })))
                .child(label(tr("Ctrl+A Selects All · Arrows Move · Enter Applies")));
        }
        bar = bar
            .child(sep())
            .child(tool_button("flip-h", tr("Mirror Drawing Horizontally"), self.mirror_x, t).on_click(cx.listener(|v, _, _, cx| {
                v.mirror_x = !v.mirror_x;
                cx.notify();
            })))
            .child(tool_button("flip-v", tr("Mirror Drawing Vertically"), self.mirror_y, t).on_click(cx.listener(|v, _, _, cx| {
                v.mirror_y = !v.mirror_y;
                cx.notify();
            })))
            .child(label(tr("Tile Grid")))
            .child(segmented(
                "tile",
                &[(0u32, tr("Off")), (8, "8"), (16, "16"), (32, "32")],
                &self.tile,
                {
                    let ent = ent.clone();
                    move |n, cx| {
                        ent.update(cx, |v, cx| {
                            v.tile = n;
                            cx.notify();
                        })
                    }
                },
                t,
            ))
            .child(sep());
        let op = |id: &'static str, ic: &'static str, tip: &'static str, f: fn(&RgbaImage) -> RgbaImage, cx: &mut Context<Self>| {
            icon_button(ic, tip, t).id(id).on_click(cx.listener(move |v, _, _, cx| {
                v.transform(f);
                cx.notify();
            }))
        };
        bar.child(op("op-fh", "flip-h", tr("Flip Horizontal"), image::imageops::flip_horizontal, cx))
            .child(op("op-fv", "flip-v", tr("Flip Vertical"), image::imageops::flip_vertical, cx))
            .child(op("op-rcw", "rotate-right", tr("Rotate 90° Clockwise"), image::imageops::rotate90, cx))
            .child(op("op-rccw", "rotate-left", tr("Rotate 90° Counter Clockwise"), image::imageops::rotate270, cx))
            .child(op("op-x2", "zoom-in", tr("Scale ×2 (Nearest)"), |c| draw::scale(c, 2, 1), cx))
            .child(op("op-half", "zoom-out", tr("Scale ½ (Nearest)"), |c| draw::scale(c, 1, 2), cx))
            .child(icon_button("clear", tr("Clear Canvas"), t).id("op-clear").on_click(cx.listener(|v, _, _, cx| {
                v.clear_active_layer();
                cx.notify();
            })))
            .child(button("op-resize", tr("Canvas Size…"), ButtonKind::Normal, t).on_click(cx.listener(|v, _, _, cx| {
                let (w, h) = v.size();
                v.new_w = w;
                v.new_h = h;
                v.show_resize = true;
                cx.notify();
            })))
    }

    fn swatch(&self, id: impl Into<ElementId>, c: Color, sel: bool, size_px: f32, t: &Theme) -> gpui::Stateful<gpui::Div> {
        let checker = checker_colors(t);
        div()
            .id(id)
            .size(px(size_px))
            .rounded_sm()
            .border_2()
            .border_color(if sel { t.accent } else { t.border })
            .when(c[3] == 0, |d| d.bg(checker.1).child(div().size_full().flex().items_center().justify_center().text_xs().text_color(t.text_muted).child("∅")))
            .when(c[3] != 0, |d| d.bg(rgba(c)))
            .cursor_pointer()
    }

    pub(super) fn side_panel(&mut self, t: &Theme, window: &mut Window, cx: &mut Context<Self>) -> gpui::Stateful<gpui::Div> {
        let (typed, field) = edited_text_field(ElementId::Name("hex".into()), &hex(self.primary), "#RRGGBB".into(), window, cx);
        if let Some(c) = typed.and_then(|s| parse_hex(&s)) {
            self.primary = c;
        }
        let cur = self.primary;
        let ent = cx.entity();
        // Primary / secondary with swap.
        let pair = div()
            .flex()
            .items_center()
            .gap_2()
            .child(self.swatch("prim", self.primary, true, 36.0, t).tooltip(tooltip_text(tr("Primary Color (Left Click)"))))
            .child(self.swatch("sec", self.secondary, false, 28.0, t).tooltip(tooltip_text(tr("Secondary Color (Right Click)"))).on_click(cx.listener(|v, _, _, cx| {
                std::mem::swap(&mut v.primary, &mut v.secondary);
                cx.notify();
            })))
            .child(icon_button("split", tr("Swap Colors (X)"), t).on_click(cx.listener(|v, _, _, cx| {
                std::mem::swap(&mut v.primary, &mut v.secondary);
                cx.notify();
            })));
        let alpha = ((cur[3] as f32 / 255.0) * 4.0).round() as u32;
        let opacity = segmented(
            "alpha",
            &[(4u32, "100%"), (3, "75%"), (2, "50%"), (1, "25%")],
            &alpha.max(1),
            move |a, cx| {
                ent.update(cx, |v, cx| {
                    if v.primary[3] > 0 {
                        v.primary[3] = (a * 255 / 4) as u8;
                    }
                    cx.notify();
                })
            },
            t,
        );
        let grid_of = |prefix: &'static str, colors: Vec<Color>, cx: &mut Context<Self>| {
            let mut g = div().flex().flex_wrap().gap_1();
            for (i, c) in colors.into_iter().enumerate() {
                g = g.child(self.swatch(ElementId::Name(format!("{prefix}-{i}").into()), c, c == cur, 24.0, t).on_click(cx.listener(move |v, ev: &gpui::ClickEvent, _, cx| {
                    if ev.modifiers().shift {
                        v.secondary = c;
                    } else {
                        v.set_primary(c);
                    }
                    cx.notify();
                })));
            }
            g
        };
        let mut palette: Vec<Color> = PALETTE.iter().map(|&c| [(c >> 16) as u8, (c >> 8) as u8, c as u8, 255]).collect();
        palette.push([0, 0, 0, 0]);
        let mut panel = side_panel(t, 260.0)
            .children(self.layers_card(t, cx))
            .child(
                card(Some(tr("Color")), t)
                .child(pair)
                .child(div().pt_2().child(field))
                .child(div().pt_2().child(opacity))
                .child(div().pt_2().child(grid_of("pal", palette, cx)))
                .child(muted(tr("Shift+Click a Swatch Sets the Secondary Color"), t)),
        );
        if !self.recent.is_empty() {
            panel = panel.child(card(Some(tr("Recent Colors")), t).child(grid_of("rec", self.recent.clone(), cx)));
        }
        let img_colors = match &self.image_colors {
            Some(c) => grid_of("img", c.clone(), cx).into_any_element(),
            None => button("img-pal", tr("Palette from Image"), ButtonKind::Normal, t)
                .on_click(cx.listener(|v, _, _, cx| {
                    v.image_colors = v.canvas.as_ref().map(|c| draw::image_palette(c, 48));
                    cx.notify();
                }))
                .into_any_element(),
        };
        panel = panel.child(card(Some(tr("Image Colors")), t).child(img_colors));
        // Live preview at 1× and 2×.
        let (w, h) = self.size();
        if let Some(img) = self.cache.clone() {
            let k = (96.0 / w.max(h).max(1) as f32).clamp(1.0, 4.0).floor();
            let preview = |s: f32| {
                let img = img.clone();
                div().size(px((w as f32 * s).min(220.0))).h(px((h as f32 * s).min(220.0))).child(
                    canvas(
                        |_, _, _| {},
                        move |b, _, win, _| {
                            let _ = win.paint_image(b, b, Default::default(), 0.0, img.clone(), 0, false);
                        },
                    )
                    .size_full(),
                )
            };
            panel = panel.child(card(Some(tr("Preview")), t).child(div().flex().items_end().gap_3().child(preview(1.0)).when(k > 1.0, |d| d.child(preview(k)))));
        }
        let export = segmented(
            "scale",
            &[(1u32, "1×"), (2, "2×"), (4, "4×"), (8, "8×"), (16, "16×")],
            &self.export_scale,
            {
                let ent = cx.entity();
                move |s, cx| {
                    ent.update(cx, |v, cx| {
                        v.export_scale = s;
                        cx.notify();
                    })
                }
            },
            t,
        );
        let scale = draw::scale_up(w, h, self.export_scale);
        panel = panel.child(card(Some(tr("Export Scale")), t).child(export).child(muted(trf!("Exports {w} × {h} px", w = w * scale, h = h * scale), t)));
        let info = self.hover.map(|(x, y)| {
            let c = self.canvas.as_ref().and_then(|i| i.get_pixel_checked(x as u32, y as u32)).map(|p| p.0).unwrap_or_default();
            format!("{x}, {y}  {}", hex(c))
        });
        let sel = self.selection.map(|(a, b)| trf!("Selection {w} × {h}", w = (a.0 - b.0).abs() + 1, h = (a.1 - b.1).abs() + 1));
        panel
            .child(muted(format!("{w} × {h} px"), t))
            .children(info.map(|i| div().text_xs().font_family(crate::theme::mono_font()).text_color(t.text_muted).child(i)))
            .children(sel.map(|s| muted(s, t)))
            .child(muted(tr("Right Button Uses the Secondary Color · Middle-Drag Pans · Ctrl+Scroll Zooms · [ ] Brush Size"), t))
    }

    fn layers_card(&self, t: &Theme, cx: &mut Context<Self>) -> Option<gpui::Div> {
        let stack = self.layers.as_ref()?;
        let active = stack.active_layer();
        let can_delete = stack.layers.len() > 1;
        let can_up = stack.active + 1 < stack.layers.len();
        let can_down = stack.active > 0;
        let controls = div()
            .flex()
            .items_center()
            .gap_1()
            .child(icon_button("plus", tr("New Layer"), t).id("ly-add").on_click(cx.listener(|v, _, _, cx| {
                v.edit_layers(layers::LayerStack::add_blank);
                cx.notify();
            })))
            .child(icon_button("copy", tr("Duplicate Layer"), t).id("ly-dup").on_click(cx.listener(|v, _, _, cx| {
                v.edit_layers(layers::LayerStack::duplicate_active);
                cx.notify();
            })))
            .when(can_delete, |d| {
                d.child(icon_button("trash", tr("Delete Layer"), t).id("ly-del").on_click(cx.listener(|v, _, _, cx| {
                    v.edit_layers(|s| {
                        s.delete_active();
                    });
                    cx.notify();
                })))
            })
            .when(can_up, |d| {
                d.child(icon_button("chevron-up", tr("Move Layer Up"), t).id("ly-up").on_click(cx.listener(|v, _, _, cx| {
                    v.edit_layers(|s| {
                        s.move_up();
                    });
                    cx.notify();
                })))
            })
            .when(can_down, |d| {
                d.child(icon_button("chevron-down", tr("Move Layer Down"), t).id("ly-dn").on_click(cx.listener(|v, _, _, cx| {
                    v.edit_layers(|s| {
                        s.move_down();
                    });
                    cx.notify();
                })))
            })
            .when(can_down, |d| {
                d.child(button("ly-merge", tr("Merge"), ButtonKind::Normal, t).on_click(cx.listener(|v, _, _, cx| {
                    v.edit_layers(|s| {
                        s.merge_down();
                    });
                    cx.notify();
                })))
            })
            .when(stack.layers.len() > 1, |d| {
                d.child(button("ly-flat", tr("Flatten"), ButtonKind::Normal, t).on_click(cx.listener(|v, _, _, cx| {
                    v.edit_layers(layers::LayerStack::flatten);
                    cx.notify();
                })))
            });

        let mut list = div().flex().flex_col().gap_1().pt_2();
        for i in (0..stack.layers.len()).rev() {
            let l = &stack.layers[i];
            let is_active = i == stack.active;
            let row_bg = if is_active { with_alpha(t.accent, 0.14) } else { t.surface };
            let border = if is_active { t.accent } else { t.border };
            list = list.child(
                div()
                    .id(ElementId::Name(format!("ly-row-{i}").into()))
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .px_1p5()
                    .py_1()
                    .rounded_sm()
                    .border_1()
                    .border_color(border)
                    .bg(row_bg)
                    .cursor_pointer()
                    .on_click(cx.listener(move |v, _, _, cx| {
                        v.commit_floating();
                        if let Some(s) = v.layers.as_mut() {
                            s.set_active(i);
                        }
                        cx.notify();
                    }))
                    .child(
                        div()
                            .id(ElementId::Name(format!("ly-vis-{i}").into()))
                            .size(px(18.0))
                            .flex_none()
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded_sm()
                            .border_1()
                            .border_color(if l.visible { t.accent } else { t.border })
                            .on_click(cx.listener(move |v, _, _, cx| {
                                cx.stop_propagation();
                                v.edit_layers(|s| {
                                    if let Some(layer) = s.layers.get_mut(i) {
                                        layer.visible = !layer.visible;
                                    }
                                });
                                cx.notify();
                            }))
                            .when(l.visible, |d| d.child(icon("check", t.accent, 12.0))),
                    )
                    .child(div().flex_1().min_w_0().truncate().text_xs().child(l.name.clone()))
                    .child(div().flex_none().text_xs().text_color(t.text_muted).child(format!("{}%", l.opacity))),
            );
        }

        let mut blends = div().flex().flex_wrap().gap_1().pt_2();
        for &mode in BlendMode::ALL {
            let on = active.blend == mode;
            blends = blends.child(
                button(ElementId::Name(format!("ly-blend-{}", mode.label()).into()), tr(mode.label()), if on { ButtonKind::Primary } else { ButtonKind::Normal }, t).on_click(cx.listener(
                    move |v, _, _, cx| {
                        v.edit_layers(|s| s.active_layer_mut().blend = mode);
                        cx.notify();
                    },
                )),
            );
        }

        Some(
            card(Some(tr("Layers")), t)
                .child(controls)
                .child(list)
                .child(
                    div().flex().items_center().justify_between().pt_2().child(div().text_xs().text_color(t.text_muted).child(tr("Opacity"))).child(stepper(
                        "ly-op",
                        format!("{}%", active.opacity),
                        44.0,
                        true,
                        t,
                        cx,
                        |v: &mut PixelEditor, d, shift, cx| {
                            let step = if shift { 25 } else { 5 };
                            v.edit_layers(|s| {
                                let cur = s.active_layer().opacity as i64;
                                s.active_layer_mut().opacity = (cur + d * step).clamp(0, 100) as u8;
                            });
                            cx.notify();
                        },
                    )),
                )
                .child(blends),
        )
    }

    pub(super) fn timeline_bar(&self, t: &Theme, cx: &mut Context<Self>) -> gpui::Div {
        let Some(tl) = self.timeline.as_ref() else {
            return div();
        };
        let len = tl.len();
        let cur = tl.current;
        let delay = tl.current_delay_ms();
        let mut chips = div().flex().items_center().gap_1();
        for i in 0..len {
            let active = i == cur;
            chips = chips.child(
                button(ElementId::Name(format!("fr-{i}").into()), (i + 1).to_string(), if active { ButtonKind::Primary } else { ButtonKind::Normal }, t).on_click(cx.listener(
                    move |v, _, _, cx| {
                        v.stop_playback();
                        v.switch_frame(i);
                        cx.notify();
                    },
                )),
            );
        }
        div()
            .flex()
            .flex_none()
            .flex_wrap()
            .items_center()
            .gap_1p5()
            .px_3()
            .py_1p5()
            .bg(t.bg_alt)
            .border_t_1()
            .border_color(t.border)
            .child(div().text_xs().text_color(t.text_muted).child(tr("Frames")))
            .child(chips)
            .child(icon_button("plus", tr("New Frame"), t).id("fr-add").on_click(cx.listener(|v, _, _, cx| {
                v.add_frame_blank();
                cx.notify();
            })))
            .child(icon_button("copy", tr("Duplicate Frame"), t).id("fr-dup").on_click(cx.listener(|v, _, _, cx| {
                v.duplicate_frame();
                cx.notify();
            })))
            .when(len > 1, |d| {
                d.child(icon_button("trash", tr("Delete Frame"), t).id("fr-del").on_click(cx.listener(|v, _, _, cx| {
                    v.delete_frame();
                    cx.notify();
                })))
            })
            .when(cur > 0, |d| {
                d.child(icon_button("chevron-left", tr("Move Frame Earlier"), t).id("fr-prev").on_click(cx.listener(|v, _, _, cx| {
                    v.move_frame(false);
                    cx.notify();
                })))
            })
            .when(cur + 1 < len, |d| {
                d.child(icon_button("chevron-right", tr("Move Frame Later"), t).id("fr-next").on_click(cx.listener(|v, _, _, cx| {
                    v.move_frame(true);
                    cx.notify();
                })))
            })
            .child(div().w(px(1.0)).h(px(20.0)).bg(t.border))
            .child(stepper(
                "fr-ms",
                format!("{delay} ms"),
                52.0,
                true,
                t,
                cx,
                |v: &mut PixelEditor, d, shift, cx| {
                    let step = if shift { 50 } else { 10 };
                    if let Some(tl) = v.timeline.as_mut() {
                        let next = (tl.current_delay_ms() as i64 + d * step).clamp(MIN_DELAY_MS as i64, MAX_DELAY_MS as i64) as u32;
                        tl.set_current_delay_ms(next);
                    }
                    cx.notify();
                },
            ))
            .child(button("fr-onion", tr("Onion Skin"), if self.onion_skin { ButtonKind::Primary } else { ButtonKind::Normal }, t).on_click(cx.listener(|v, _, _, cx| {
                v.onion_skin = !v.onion_skin;
                v.refresh_onion();
                cx.notify();
            })))
            .when(len > 1, |d| {
                d.child(icon_text_button(
                    "fr-play",
                    if self.playing { "stop" } else { "play" },
                    if self.playing { tr("Stop") } else { tr("Play") },
                    ButtonKind::Normal,
                    t,
                )
                .on_click(cx.listener(|v, _, _, cx| {
                    v.toggle_playback(cx);
                    cx.notify();
                })))
                .child(icon_text_button("fr-gif", "upload", tr("Export GIF…"), ButtonKind::Primary, t).on_click(cx.listener(|v, _, _, cx| v.export_gif(cx))))
            })
    }

    fn size_steppers(&self, t: &Theme, cx: &mut Context<Self>) -> gpui::Div {
        div()
            .flex()
            .items_center()
            .gap_2()
            .child(stepper("nw", format!("{}", self.new_w), 40.0, true, t, cx, |v: &mut PixelEditor, d, shift, cx| {
                v.new_w = (v.new_w as i64 + d * if shift { 16 } else { 1 }).clamp(1, MAX_SIDE as i64) as u32;
                cx.notify();
            }))
            .child("×")
            .child(stepper("nh", format!("{}", self.new_h), 40.0, true, t, cx, |v: &mut PixelEditor, d, shift, cx| {
                v.new_h = (v.new_h as i64 + d * if shift { 16 } else { 1 }).clamp(1, MAX_SIDE as i64) as u32;
                cx.notify();
            }))
    }

    pub(super) fn new_card(&self, t: &Theme, cx: &mut Context<Self>) -> gpui::Div {
        let ent = cx.entity();
        let e2 = ent.clone();
        let square = if self.new_w == self.new_h { self.new_w } else { 0 };
        card(Some(tr("New Canvas")), t)
            .w(px(440.0))
            .child(row(
                tr("Size"),
                None,
                segmented(
                    "new-size",
                    &[(8u32, "8"), (16, "16"), (32, "32"), (48, "48"), (64, "64"), (128, "128")],
                    &square,
                    move |n, cx| {
                        ent.update(cx, |v, cx| {
                            v.new_w = n;
                            v.new_h = n;
                            cx.notify();
                        })
                    },
                    t,
                ),
                t,
            ))
            .child(row(tr("Custom"), None, self.size_steppers(t, cx), t))
            .child(row(
                tr("Background"),
                None,
                segmented(
                    "new-bg",
                    &[(true, tr("Transparent")), (false, tr("White"))],
                    &self.new_transparent,
                    move |b, cx| {
                        e2.update(cx, |v, cx| {
                            v.new_transparent = b;
                            cx.notify();
                        })
                    },
                    t,
                ),
                t,
            ))
            .child(
                div()
                    .flex()
                    .gap_2()
                    .pt_2()
                    .justify_end()
                    .when(self.canvas.is_some(), |d| {
                        d.child(button("new-cancel", tr("Cancel"), ButtonKind::Normal, t).on_click(cx.listener(|v, _, _, cx| {
                            v.show_new = false;
                            cx.notify();
                        })))
                    })
                    .when(self.canvas.is_none(), |d| d.child(button("new-open", tr("Open Image…"), ButtonKind::Normal, t).on_click(cx.listener(|v, _, _, cx| v.pick(cx)))))
                    .child(button("new-create", tr("Create"), ButtonKind::Primary, t).on_click(cx.listener(|v, _, w, cx| {
                        v.replacing(w, cx, |v, cx| {
                            v.create();
                            cx.notify();
                        })
                    }))),
            )
            .child(muted(trf!("Images up to {max} × {max} px can be opened; larger ones can be downscaled.", max = MAX_SIDE), t))
    }

    pub(super) fn resize_card(&self, t: &Theme, cx: &mut Context<Self>) -> gpui::Div {
        let ent = cx.entity();
        let (w, h) = self.size();
        card(Some(tr("Canvas Size")), t)
            .w(px(420.0))
            .child(muted(trf!("Current Size: {w} × {h} px · Pixels are kept, not scaled", w, h), t))
            .child(row(tr("New Size"), None, self.size_steppers(t, cx), t))
            .child(row(
                tr("Anchor"),
                None,
                segmented(
                    "anchor",
                    &[(true, tr("Center")), (false, tr("Top Left"))],
                    &self.resize_center,
                    move |b, cx| {
                        ent.update(cx, |v, cx| {
                            v.resize_center = b;
                            cx.notify();
                        })
                    },
                    t,
                ),
                t,
            ))
            .child(
                div()
                    .flex()
                    .gap_2()
                    .pt_2()
                    .justify_end()
                    .child(button("rs-cancel", tr("Cancel"), ButtonKind::Normal, t).on_click(cx.listener(|v, _, _, cx| {
                        v.show_resize = false;
                        cx.notify();
                    })))
                    .child(button("rs-ok", tr("Resize"), ButtonKind::Primary, t).on_click(cx.listener(|v, _, _, cx| {
                        let (w, h, a) = (v.new_w, v.new_h, if v.resize_center { Anchor::Center } else { Anchor::TopLeft });
                        v.transform_with(|c| draw::resize_canvas(c, w, h, a));
                        v.show_resize = false;
                        v.fit_pending = true;
                        cx.notify();
                    }))),
            )
    }

    pub(super) fn large_card(&self, t: &Theme, cx: &mut Context<Self>) -> Option<gpui::Div> {
        let (p, img) = self.large.as_ref()?;
        let name = p.file_name().unwrap_or_default().to_string_lossy().into_owned();
        Some(
            card(Some(tr("Image Too Large")), t)
                .w(px(440.0))
                .child(muted(trf!("{name} is {w} × {h} px. The pixel editor works with images up to {max} px.", name, w = img.width(), h = img.height(), max = MAX_SIDE), t))
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap_2()
                        .pt_2()
                        .child(button("ds-cancel", tr("Cancel"), ButtonKind::Normal, t).on_click(cx.listener(|v, _, _, cx| {
                            v.large = None;
                            cx.notify();
                        })))
                        .child(div().flex_1())
                        .child(button("ds-64", tr("Fit 64 px"), ButtonKind::Normal, t).on_click(cx.listener(|v, _, _, cx| v.downscale_large(64, cx))))
                        .child(button("ds-128", tr("Fit 128 px"), ButtonKind::Normal, t).on_click(cx.listener(|v, _, _, cx| v.downscale_large(128, cx))))
                        .child(button("ds-512", tr("Fit 512 px"), ButtonKind::Primary, t).on_click(cx.listener(|v, _, _, cx| v.downscale_large(MAX_SIDE, cx)))),
                ),
        )
    }
}
