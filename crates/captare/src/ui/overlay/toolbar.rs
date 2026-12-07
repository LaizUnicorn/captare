//! The in-capture annotation toolbar.

use super::*;

impl OverlayView {
    pub(super) fn annotation_toolbar(&self, st: &ToolbarState, theme: &Theme, cx: &mut Context<Self>) -> gpui::Stateful<gpui::Div> {
        let sess = self.session.clone();
        let panel = || div().flex().items_center().gap(px(2.0)).p(px(4.0)).rounded_lg().bg(with_alpha(theme.bg, 0.96)).border_1().border_color(theme.border).shadow_lg();
        let sep = || div().w(px(1.0)).h(px(20.0)).mx(px(3.0)).bg(theme.border);
        let grip = div()
            .id("ann-grip")
            .w(px(16.0))
            .h(px(30.0))
            .flex()
            .items_center()
            .justify_center()
            .cursor(CursorStyle::OpenHand)
            .child(icon("grip", theme.text_muted, 16.0))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, ev: &MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                    let origin = this.tb_bounds.map(|b| b.origin).unwrap_or(ev.position);
                    let g = this.global(origin);
                    let m = this.global(ev.position);
                    let end = this.tb_bounds.map(|b| this.global(b.bottom_right())).unwrap_or(g);
                    this.session.update(cx, |s, cx| {
                        s.toolbar_pos = Some(g);
                        s.toolbar_size = (end.0 - g.0, end.1 - g.1);
                        s.toolbar_grab = Some((m.0 - g.0, m.1 - g.1));
                        cx.notify();
                    });
                }),
            );
        let mut bar = panel().child(grip);
        for (i, &(t, ic, tip, _)) in ATool::ALL.iter().enumerate() {
            if matches!(i, 2 | 7 | 10 | 13) {
                bar = bar.child(sep());
            }
            let sess = sess.clone();
            bar = bar.child(tool_button(ic, tr(tip), st.tool == t, theme).size(px(30.0)).on_click(move |_, _, cx| {
                sess.update(cx, |s, cx| s.set_tool(t, cx));
            }));
        }
        let s1 = sess.clone();
        let s2 = sess.clone();
        let s3 = sess.clone();
        bar = bar
            .child(sep())
            .child(icon_button("undo", tr("Undo (Ctrl+Z)"), theme).size(px(30.0)).when(!st.can_undo, |e| e.opacity(0.4)).on_click(move |_, _, cx| {
                s1.update(cx, |s, cx| s.undo(cx));
            }))
            .child(icon_button("redo", tr("Redo (Ctrl+Y)"), theme).size(px(30.0)).when(!st.can_redo, |e| e.opacity(0.4)).on_click(move |_, _, cx| {
                s2.update(cx, |s, cx| s.redo(cx));
            }))
            .child(icon_button("trash", tr("Delete Selected (Del)"), theme).size(px(30.0)).when(!st.has_selected, |e| e.opacity(0.4)).on_click(move |_, _, cx| {
                s3.update(cx, |s, cx| s.delete_selected(cx));
            }));

        let mut col = div()
            .id("ann-toolbar")
            .relative()
            .flex()
            .flex_col()
            .items_center()
            .gap(px(4.0))
            .cursor(CursorStyle::Arrow)
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
            .child(bar);

        // Options for the active tool / selected shape.
        let o = st.opts;
        if o.color || o.width || o.font || o.strength {
            let mut strip = panel().px(px(8.0)).gap(px(6.0)).text_xs().text_color(theme.text_muted);
            if o.color {
                for (i, &c) in SWATCHES.iter().enumerate() {
                    let sess = sess.clone();
                    let col = crgba(c, 255);
                    let sel = st.color.0[..3] == col.0[..3];
                    strip = strip.child(
                        color_swatch(
                            gpui::ElementId::Name(format!("ann-sw-{i}").into()),
                            gpui::rgb(c),
                            18.0,
                            true,
                            if sel { theme.accent } else { with_alpha(gpui::rgb(0x808080), 0.6) },
                        )
                        .on_click(move |_, _, cx| {
                            sess.update(cx, |s, cx| s.set_color(col, cx));
                        }),
                    );
                }
                strip = strip.child(div().size(px(24.0)).rounded_md().bg(from_core(st.color)).border_1().border_color(theme.border));
            }
            let levels = |id: &'static str, label: &'static str, names: [&'static str; 3], cur: usize, f: fn(&mut Session, usize, &mut Context<Session>)| {
                let mut g = div().flex().items_center().gap(px(2.0)).child(div().mr(px(2.0)).child(label));
                for (i, n) in names.into_iter().enumerate() {
                    let sess = sess.clone();
                    let hover = theme.surface_hover;
                    g = g.child(
                        div()
                            .id(gpui::ElementId::Name(format!("{id}-{i}").into()))
                            .px(px(7.0))
                            .py(px(2.0))
                            .rounded_md()
                            .cursor_pointer()
                            .when(cur == i, |e| e.bg(theme.accent).text_color(theme.accent_text))
                            .when(cur != i, |e| e.text_color(theme.text).hover(move |s| s.bg(hover)))
                            .child(n)
                            .on_click(move |_, _, cx| {
                                sess.update(cx, |s, cx| f(s, i, cx));
                            }),
                    );
                }
                g
            };
            if o.width {
                strip = strip.child(sep()).child(levels("ann-w", tr("Width"), [tr("S"), tr("M"), tr("L")], st.width_level, Session::set_width));
            }
            if o.font {
                strip = strip.child(sep()).child(levels("ann-f", tr("Size"), [tr("S"), tr("M"), tr("L")], st.font_level, Session::set_font));
            }
            if o.strength {
                strip = strip.child(sep()).child(levels("ann-s", tr("Strength"), [tr("Low"), tr("Med"), tr("High")], st.strength_level, Session::set_strength));
            }
            col = col.child(strip);
        }
        let view = cx.entity();
        col.child(
            canvas(
                move |b, _, cx| {
                    view.update(cx, |v, _| v.tb_bounds = Some(b));
                },
                |_, _, _, _| {},
            )
            .absolute()
            .top_0()
            .left_0()
            .size_full(),
        )
    }
}
