//! Drop-down menus: Edit, Image and Options (ShareX's editor menus), plus the color,
//! emoji, font and shadow popovers.

use super::selection::Order;
use super::*;

/// A menu row: icon, label and an optional shortcut hint.
fn item(id: impl Into<gpui::ElementId>, ic: &'static str, label: impl Into<gpui::SharedString>, keys: &'static str, theme: &Theme) -> gpui::Stateful<gpui::Div> {
    let hover = theme.surface_hover;
    div()
        .id(id)
        .flex()
        .items_center()
        .gap_2()
        .px_2()
        .h(px(28.0))
        .rounded_md()
        .cursor_pointer()
        .text_sm()
        .hover(move |s| s.bg(hover))
        .child(icon(ic, theme.text_muted, 15.0))
        .child(div().flex_1().min_w_0().truncate().child(label.into()))
        .child(div().text_xs().text_color(theme.text_muted).child(keys))
}

/// A menu row with a check mark.
fn check(id: &'static str, label: &'static str, on: bool, theme: &Theme) -> gpui::Stateful<gpui::Div> {
    let hover = theme.surface_hover;
    div()
        .id(id)
        .flex()
        .items_center()
        .gap_2()
        .px_2()
        .h(px(28.0))
        .rounded_md()
        .cursor_pointer()
        .text_sm()
        .hover(move |s| s.bg(hover))
        .child(div().size(px(15.0)).flex_none().flex().items_center().justify_center().when(on, |d| d.child(icon("check", theme.accent, 14.0))))
        .child(div().flex_1().min_w_0().truncate().child(label))
}

fn heading(t: &'static str, theme: &Theme) -> gpui::Div {
    div().px_2().pt_2().pb_1().text_xs().text_color(theme.text_muted).child(t)
}

fn panel(theme: &Theme) -> gpui::Div {
    div()
        .absolute()
        .p_1()
        .flex()
        .flex_col()
        .rounded_lg()
        .bg(theme.bg)
        .border_1()
        .border_color(theme.border)
        .shadow_lg()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
}

impl Editor {
    pub(super) fn edit_menu(&self, theme: &Theme, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let run = |f: fn(&mut Editor, &mut Window, &mut Context<Editor>)| {
            cx.listener(move |e: &mut Editor, _: &gpui::ClickEvent, w: &mut Window, cx: &mut Context<Editor>| {
                e.menu = None;
                f(e, w, cx);
                cx.notify();
            })
        };
        panel(theme)
            .top(px(46.0))
            .left(px(8.0))
            .w(px(270.0))
            .child(item("m-undo", "undo", tr("Undo"), "Ctrl+Z", theme).on_click(run(|e, _, cx| e.undo_(cx))))
            .child(item("m-redo", "redo", tr("Redo"), "Ctrl+Y", theme).on_click(run(|e, _, cx| e.redo(cx))))
            .child(heading(tr("Shapes"), theme))
            .child(item("m-paste", "clipboard", tr("Paste Image / Text / Shapes"), "Ctrl+V", theme).on_click(run(|e, _, cx| e.paste(cx))))
            .child(item("m-copy", "copy", tr("Copy Shapes"), "Ctrl+C", theme).on_click(run(|e, _, _| {
                e.copy_shapes();
            })))
            .child(item("m-cut", "cut", tr("Cut Shapes"), "Ctrl+X", theme).on_click(run(|e, _, cx| e.cut_shapes(cx))))
            .child(item("m-dup", "combine", tr("Duplicate"), "Ctrl+D", theme).on_click(run(|e, _, cx| e.duplicate(cx))))
            .child(item("m-all", "select", tr("Select All"), "Ctrl+A", theme).on_click(run(|e, _, _| e.select_all())))
            .child(item("m-del", "trash", tr("Delete"), "Del", theme).on_click(run(|e, _, cx| e.delete_selected(cx))))
            .child(item("m-delall", "clear", tr("Delete All"), "Shift+Del", theme).on_click(run(|e, _, cx| e.clear_all(cx))))
            .child(heading(tr("Order"), theme))
            .child(item("m-top", "to-front", tr("Bring to Front"), "Home", theme).on_click(run(|e, _, cx| e.reorder(Order::Top, cx))))
            .child(item("m-up", "to-front", tr("Bring Forward"), "Page Up", theme).on_click(run(|e, _, cx| e.reorder(Order::Up, cx))))
            .child(item("m-down", "to-back", tr("Send Backward"), "Page Down", theme).on_click(run(|e, _, cx| e.reorder(Order::Down, cx))))
            .child(item("m-bottom", "to-back", tr("Send to Back"), "End", theme).on_click(run(|e, _, cx| e.reorder(Order::Bottom, cx))))
    }

    /// The Image menu: files, size, transforms and effects.
    pub(super) fn image_menu(&self, theme: &Theme, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let op = |id: &'static str, ic: &'static str, label: &'static str, keys: &'static str, op: ImageOp, cx: &mut Context<Self>| {
            item(id, ic, label, keys, theme).on_click(cx.listener(move |e, _, _, cx| {
                e.menu = None;
                e.apply_image_op(op, cx);
            }))
        };
        let run = |f: fn(&mut Editor, &mut Window, &mut Context<Editor>)| {
            cx.listener(move |e: &mut Editor, _: &gpui::ClickEvent, w: &mut Window, cx: &mut Context<Editor>| {
                e.menu = None;
                f(e, w, cx);
                cx.notify();
            })
        };
        let presets: Vec<String> = AppState::config(cx).effect_presets.iter().map(|p| p.name.clone()).collect();
        let mut left = div()
            .flex()
            .flex_col()
            .w(px(260.0))
            .child(heading(tr("File"), theme))
            .child(item("op-new", "plus", tr("New Image…"), "Ctrl+N", theme).on_click(run(|e, _, _| e.open_dialog(Dialog::NewImage))))
            .child(item("op-open", "folder", tr("Open Image…"), "Ctrl+O", theme).on_click(run(|e, _, cx| e.action_open(cx))))
            .child(item("op-recent", "history", tr("Recent Images…"), "", theme).on_click(run(|e, _, _| e.open_dialog(Dialog::Recent))))
            // In the middle of the visible (cropped) part, as pasted pictures are.
            .child(item("op-insf", "image", tr("Insert Image File…"), "", theme).on_click(run(|e, _, cx| {
                let at = e.visible_centre();
                e.insert_sticker(at, cx)
            })))
            .child(item("op-inss", "screen-image", tr("Insert Image from Screen…"), "", theme).on_click(run(|e, _, cx| {
                let at = e.visible_centre();
                e.insert_from_screen(at, cx)
            })))
            .child(item("op-print", "file", tr("Print…"), "Ctrl+P", theme).on_click(run(|e, _, cx| e.action_print(cx))))
            .child(heading(tr("Size"), theme))
            .child(item("op-size", "fit", tr("Image Size…"), "", theme).on_click(run(|e, _, _| e.open_dialog(Dialog::ImageSize))))
            .child(item("op-canvas", "fullscreen", tr("Canvas Size…"), "", theme).on_click(run(|e, _, _| e.open_dialog(Dialog::CanvasSize))))
            .child(item("op-crop", "crop", tr("Crop Image"), "C", theme).on_click(run(|e, _, cx| e.set_tool(Tool::Crop, cx))))
            .child(op("op-ac", "crop", tr("Auto Crop"), "", ImageOp::AutoCrop, cx))
            .child(op("op-nocrop", "close", tr("Remove Crop"), "", ImageOp::ClearCrop, cx));
        left = left
            .child(heading(tr("Rotate & Flip"), theme))
            .child(op("op-rr", "rotate-right", tr("Rotate 90° Clockwise"), "Ctrl+Shift+R", ImageOp::RotateRight, cx))
            .child(op("op-rl", "rotate-left", tr("Rotate 90° Counter Clockwise"), "", ImageOp::RotateLeft, cx))
            .child(op("op-r180", "rotate-right", tr("Rotate 180°"), "", ImageOp::Rotate180, cx))
            .child(op("op-fh", "flip-h", tr("Flip Horizontal"), "", ImageOp::FlipH, cx))
            .child(op("op-fv", "flip-v", tr("Flip Vertical"), "", ImageOp::FlipV, cx));
        let mut right = div()
            .flex()
            .flex_col()
            .w(px(240.0))
            .child(heading(tr("Effects"), theme))
            .child(op("op-border", "rect", tr("Add Border"), "", ImageOp::Border, cx))
            .child(op("op-shadow", "shadow", tr("Add Shadow"), "", ImageOp::Shadow, cx))
            .child(op("op-round", "rect", tr("Rounded Corners"), "", ImageOp::RoundedCorners, cx))
            .child(op("op-fxwin", "effects", tr("Image Effects…"), "", ImageOp::EffectsWindow, cx))
            .child(op("op-show", "effects", tr("Gradient Background"), "", ImageOp::Showcase, cx))
            .child(op("op-frame-mac", "window", tr("macOS Window Frame"), "", ImageOp::Frame(captare_core::effects::FrameStyle::Mac), cx))
            .child(op("op-frame-win", "window", tr("Windows 11 Window Frame"), "", ImageOp::Frame(captare_core::effects::FrameStyle::Windows), cx))
            .child(op("op-inshadow", "shadow", tr("Inner Shadow"), "", ImageOp::InnerShadow, cx))
            .child(op("op-gray", "palette", tr("Grayscale"), "", ImageOp::Grayscale, cx))
            .child(op("op-inv", "palette", tr("Invert Colors"), "", ImageOp::Invert, cx))
            .child(op("op-sharp", "effects", tr("Sharpen"), "", ImageOp::Sharpen, cx))
            .child(item("op-bgpanel", "palette", tr("Background Settings…"), "", theme).on_click(cx.listener(|e, _, _, cx| {
                e.menu = None;
                e.show_bg_panel = !e.show_bg_panel;
                cx.notify();
            })))
            .child(op("op-flatten", "combine", tr("Flatten Image"), "Ctrl+Shift+F", ImageOp::Flatten, cx));
        if !presets.is_empty() {
            right = right.child(heading(tr("Image Effect Presets"), theme));
            for (i, name) in presets.into_iter().enumerate() {
                right = right.child(item(gpui::ElementId::Name(format!("op-preset-{i}").into()), "effects", name, "", theme).on_click(cx.listener(move |e, _, _, cx| {
                    e.menu = None;
                    e.apply_image_op(ImageOp::Preset(i), cx);
                })));
            }
        }
        panel(theme).top(px(46.0)).right(px(250.0)).flex_row().gap_1().child(left).child(div().w(px(1.0)).bg(theme.border)).child(right)
    }

    /// Options (ShareX: editor start mode, zoom to fit, auto copy, auto close…).
    pub(super) fn options_menu(&self, theme: &Theme, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let p = &self.prefs;
        let toggle = |id: &'static str, label: &'static str, on: bool, f: fn(&mut Prefs), cx: &mut Context<Self>| {
            check(id, label, on, theme).on_click(cx.listener(move |e, _, _, cx| {
                f(&mut e.prefs);
                e.save_prefs();
                cx.notify();
            }))
        };
        let modes = [
            (StartMode::AutoSize, tr("Auto Size")),
            (StartMode::Normal, tr("Normal Window")),
            (StartMode::Maximized, tr("Maximized")),
            (StartMode::PreviousState, tr("Previous Size and Position")),
            (StartMode::Fullscreen, tr("Fullscreen")),
        ];
        let mut start = div().flex().flex_col();
        for (i, (m, label)) in modes.into_iter().enumerate() {
            start = start.child(check(["sm-0", "sm-1", "sm-2", "sm-3", "sm-4"][i], label, p.start_mode == m, theme).on_click(cx.listener(move |e, _, _, cx| {
                e.prefs.start_mode = m;
                e.save_prefs();
                cx.notify();
            })));
        }
        let grid_size = p.grid_size;
        panel(theme)
            .top(px(46.0))
            .right(px(200.0))
            .w(px(350.0))
            .child(heading(tr("Editor"), theme))
            .child(toggle("o-remember", tr("Remember Tool Options"), p.remember, |p| p.remember = !p.remember, cx))
            .child(toggle("o-fit", tr("Zoom to Fit on Open"), p.zoom_to_fit, |p| p.zoom_to_fit = !p.zoom_to_fit, cx))
            .child(toggle("o-copy", tr("Auto Copy Image to Clipboard"), p.auto_copy, |p| p.auto_copy = !p.auto_copy, cx))
            .child(toggle("o-close", tr("Auto Close Editor on Task"), p.auto_close, |p| p.auto_close = !p.auto_close, cx))
            .child(toggle("o-select", tr("Switch to Selection Tool After Drawing"), p.select_after_draw, |p| p.select_after_draw = !p.select_after_draw, cx))
            .child(toggle("o-grow", tr("Grow the Canvas When Drawing Past the Edge"), p.grow_canvas, |p| p.grow_canvas = !p.grow_canvas, cx))
            .child(item("o-keys", "keyboard", tr("Tool Shortcuts…"), "", theme).on_click(cx.listener(|e, _, _, cx| {
                e.open_dialog(Dialog::Shortcuts);
                cx.notify();
            })))
            .child(toggle("o-fps", tr("Show FPS"), p.show_fps, |p| p.show_fps = !p.show_fps, cx))
            .child(check("o-bars", tr("Show Toolbars (Ctrl+H)"), self.show_toolbars, theme).on_click(cx.listener(|e, _, _, cx| {
                e.show_toolbars = !e.show_toolbars;
                cx.notify();
            })))
            .child(heading(tr("Grid"), theme))
            .child(toggle("o-grid", tr("Show Grid"), p.show_grid, |p| p.show_grid = !p.show_grid, cx))
            .child(toggle("o-snap", tr("Snap to Grid"), p.snap_to_grid, |p| p.snap_to_grid = !p.snap_to_grid, cx))
            .child(div().flex().items_center().gap_2().px_2().h(px(30.0)).text_sm().child(div().flex_1().min_w_0().child(tr("Grid Size"))).child(crate::ui::widgets::stepper(
                "grid-size",
                format!("{grid_size} px"),
                48.0,
                true,
                theme,
                cx,
                |e: &mut Editor, d, shift, cx| {
                    e.prefs.grid_size = (e.prefs.grid_size as i64 + d * if shift { 16 } else { 2 }).clamp(2, 512) as u32;
                    cx.notify();
                },
            )))
            .child(heading(tr("Editor Start Mode"), theme))
            .child(start)
            .child(heading(tr("Reset"), theme))
            .child(item("o-reset", "undo", tr("Reset Tool Options"), "", theme).on_click(cx.listener(|e, _, _, cx| {
                e.prefs.styles = Prefs::default().styles;
                e.save_prefs();
                cx.notify();
            })))
    }

    /// Custom color popover: extended palette and hex entry.
    pub(super) fn color_menu(&self, theme: &Theme, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        const MORE: &[u32] = &[
            0x7f1d1d, 0xb91c1c, 0xef4444, 0xfca5a5, 0x7c2d12, 0xea580c, 0xfb923c, 0xfed7aa, 0x713f12, 0xca8a04, 0xfacc15, 0xfef08a, 0x14532d, 0x16a34a, 0x4ade80, 0xbbf7d0,
            0x164e63, 0x0891b2, 0x22d3ee, 0xa5f3fc, 0x1e3a8a, 0x2563eb, 0x60a5fa, 0xbfdbfe, 0x4c1d95, 0x7c3aed, 0xa78bfa, 0xddd6fe, 0x831843, 0xdb2777, 0xf472b6, 0xfbcfe8,
            0x000000, 0x374151, 0x6b7280, 0x9ca3af, 0xd1d5db, 0xe5e7eb, 0xf3f4f6, 0xffffff,
        ];
        let mut grid = div().flex().flex_wrap().gap_1().w(px(8.0 * 26.0));
        for &col in MORE {
            grid = grid.child(
                div()
                    .id(gpui::ElementId::Name(format!("more-{col:06x}").into()))
                    .size(px(22.0))
                    .rounded_md()
                    .bg(gpui::rgb(col))
                    .border_1()
                    .border_color(theme.border)
                    .cursor_pointer()
                    .on_click(cx.listener(move |e, _, _, cx| {
                        e.set_color(c(col, 255), cx);
                        e.menu = None;
                    })),
            );
        }
        let (hex_state, hex_el) = crate::ui::widgets::text_field(gpui::ElementId::Name("editor-hex".into()), String::new(), "#ff8800 or #ff880080", window, cx);
        panel(theme).top(px(94.0)).left(px(56.0)).p_3().gap_2().child(grid).child(
            div()
                .flex()
                .gap_2()
                .items_center()
                .child(div().w(px(150.0)).child(hex_el))
                .child(crate::ui::widgets::button("hex-apply", tr("Apply"), ButtonKind::Primary, theme).on_click(cx.listener(move |e, _, _, cx| {
                    let text = hex_state.read(cx).as_str().to_string();
                    if let Some(col) = CRgba::parse(&text) {
                        e.set_color(col, cx);
                        e.menu = None;
                    }
                    cx.notify();
                })))
                .child(icon_button("color", tr("Pick from Image"), theme).on_click(cx.listener(|e, _, _, cx| {
                    e.start_pick();
                    e.menu = None;
                    cx.notify();
                }))),
        )
    }

    /// Emoji / sticker picker popover.
    pub(super) fn emoji_menu(&self, at: IPoint, theme: &Theme, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let ed = cx.entity().downgrade();
        let grid = crate::ui::emoji::picker("emoji", theme, cx, move |e, _, cx| {
            let _ = ed.update(cx, |ed, cx| {
                ed.menu = None;
                let size = (ed.prefs.styles[Group::Shapes.index()].font_size * 2.0).max(32.0);
                let mut s = ed.new_shape(ShapeKind::Emoji { emoji: e.to_string() }, IPoint { x: at.x - size / 2.0, y: at.y - size / 2.0 });
                s.end = IPoint { x: at.x + size / 2.0, y: at.y + size / 2.0 };
                ed.add_shape(s, cx);
            });
        });
        panel(theme).top(px(94.0)).left(px(56.0)).p_2().child(grid)
    }

    /// Font family list: the generic families, then every installed family.
    pub(super) fn font_menu(&self, theme: &Theme, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let current = self.primary().and_then(|i| self.doc.shapes.get(i)).map(|s| s.style.font_family.clone()).unwrap_or_else(|| self.style().font_family.clone());
        let generics = [("sans-serif", tr("Sans Serif")), ("serif", tr("Serif")), ("monospace", tr("Monospace"))];
        let mut list = div().id("font-list").flex().flex_col().max_h(px(380.0));
        let fonts = self.fonts.clone().unwrap_or_default();
        let names = generics.iter().map(|(v, l)| (v.to_string(), l.to_string())).chain(fonts.iter().map(|f| (f.clone(), f.clone())));
        for (i, (value, label)) in names.enumerate() {
            let on = value == current;
            list = list.child(check_dyn(i, label, on, theme).on_click(cx.listener(move |e, _, _, cx| {
                let v = value.clone();
                e.menu = None;
                e.apply(move |s| s.font_family = v.clone(), cx);
            })));
        }
        if fonts.is_empty() {
            list = list.child(div().px_2().py_1().text_xs().text_color(theme.text_muted).child(tr("Loading Fonts…")));
        }
        panel(theme).top(px(94.0)).left(px(56.0)).w(px(280.0)).child(crate::ui::scroll::scrolls("font-bar", list))
    }

    /// Shadow options (ShareX: drop shadow, shadow color, shadow offset).
    pub(super) fn shadow_menu(&self, theme: &Theme, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let style = self.primary().and_then(|i| self.doc.shapes.get(i)).map(|s| s.style.clone()).unwrap_or_else(|| self.style().clone());
        let on = style.shadow;
        let offset = style.shadow_offset;
        let shown = |v: Option<f32>| v.map(|v| format!("{}", v.round())).unwrap_or_else(|| tr("Auto").into());
        let blur = style.shadow_blur;
        let row =
            |label: &'static str, control: gpui::AnyElement| div().flex().items_center().gap_2().px_2().h(px(32.0)).text_sm().child(div().flex_1().min_w_0().truncate().child(label)).child(control);
        let step = |id: &'static str, shown: String, f: fn(&mut Style, f32), cx: &mut Context<Self>| {
            crate::ui::widgets::stepper(id, shown, 40.0, true, theme, cx, move |e: &mut Editor, d, shift, cx| {
                let v = d as f32 * if shift { 10.0 } else { 1.0 };
                e.apply(move |s| f(s, v), cx)
            })
            .into_any_element()
        };
        let mut colors = div().flex().gap_1();
        for (i, col) in
            [CRgba([0, 0, 0, 125]), CRgba([0, 0, 0, 220]), CRgba([255, 255, 255, 180]), CRgba([0xef, 0x44, 0x44, 160]), CRgba([0x3b, 0x82, 0xf6, 160])].into_iter().enumerate()
        {
            let sel = style.shadow_color == col;
            colors = colors.child(
                color_swatch(gpui::ElementId::Name(format!("shc-{i}").into()), from_core(col), 20.0, true, if sel { theme.accent } else { theme.border })
                    .on_click(cx.listener(move |e, _, _, cx| e.apply(move |s| s.shadow_color = col, cx))),
            );
        }
        panel(theme)
            .top(px(94.0))
            .right(px(16.0))
            .w(px(300.0))
            .p_2()
            .child(check("sh-on", tr("Drop Shadow"), on, theme).on_click(cx.listener(move |e, _, _, cx| e.apply(move |s| s.shadow = !on, cx))))
            .child(row(tr("Shadow Color"), colors.into_any_element()))
            .child(row(
                tr("Offset X"),
                step(
                    "sh-x",
                    shown(offset.map(|o| o.0)),
                    |s, d| {
                        let (x, y) = s.shadow_offset.unwrap_or_else(|| auto_offset(s));
                        s.shadow_offset = Some(((x + d).clamp(-100.0, 100.0), y));
                    },
                    cx,
                ),
            ))
            .child(row(
                tr("Offset Y"),
                step(
                    "sh-y",
                    shown(offset.map(|o| o.1)),
                    |s, d| {
                        let (x, y) = s.shadow_offset.unwrap_or_else(|| auto_offset(s));
                        s.shadow_offset = Some((x, (y + d).clamp(-100.0, 100.0)));
                    },
                    cx,
                ),
            ))
            .child(row(
                tr("Softness"),
                step(
                    "sh-blur",
                    shown(blur),
                    |s, d| {
                        let b = s.shadow_blur.unwrap_or(4.0 + s.width * 0.8);
                        s.shadow_blur = Some((b + d).clamp(0.0, 100.0).round());
                    },
                    cx,
                ),
            ))
            .child(item("sh-reset", "undo", tr("Automatic Offset and Softness"), "", theme).on_click(cx.listener(|e, _, _, cx| {
                e.apply(
                    |s| {
                        s.shadow_offset = None;
                        s.shadow_blur = None;
                    },
                    cx,
                )
            })))
    }
}

/// The renderer's automatic shadow offset for a style (see `annotate::render`).
fn auto_offset(s: &Style) -> (f32, f32) {
    let o = 1.5 + s.width.max(0.0) * 0.25;
    ((o).round(), (o * 1.3).round())
}

fn check_dyn(i: usize, label: String, on: bool, theme: &Theme) -> gpui::Stateful<gpui::Div> {
    let hover = theme.surface_hover;
    div()
        .id(gpui::ElementId::Name(format!("font-{i}").into()))
        .flex()
        .items_center()
        .gap_2()
        .px_2()
        .h(px(26.0))
        .flex_none()
        .rounded_md()
        .cursor_pointer()
        .text_sm()
        .hover(move |s| s.bg(hover))
        .child(div().size(px(15.0)).flex().items_center().justify_center().when(on, |d| d.child(icon("check", theme.accent, 14.0))))
        .child(div().truncate().child(label))
}
