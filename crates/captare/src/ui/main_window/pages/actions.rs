//! Capture, Upload and Tools pages: grids of action tiles.

use crate::ui::main_window::*;

impl MainWindow {
    pub(in crate::ui::main_window) fn page_capture(&self, t: &Theme, cx: &mut Context<Self>) -> gpui::Div {
        use CaptureKind as C;
        use HotkeyAction as A;
        let capture = [
            A::Capture(C::Region),
            A::Capture(C::RegionTransparent),
            A::Capture(C::RegionFreehand),
            A::Capture(C::LastRegion),
            A::Capture(C::CustomRegion),
            A::Capture(C::Fullscreen),
            A::Capture(C::ActiveMonitor),
            A::Capture(C::ActiveWindow),
            A::Capture(C::WindowPick),
            A::ScrollingCapture,
            A::AutoCapture,
            A::Ocr,
        ];
        let record = [
            A::ScreenRecord,
            A::ScreenRecordGif,
            A::ScreenRecordActiveWindow,
            A::ScreenRecordGifActiveWindow,
            A::ScreenRecordFullscreen,
            A::StartScreenRecordLastRegion,
            A::ScreenRecordGifLastRegion,
            A::ScreenRecordCustomRegion,
            A::ScreenRecordGifCustomRegion,
            A::StopRecording,
            A::PauseRecording,
            A::AbortRecording,
        ];
        let c = AppState::config(cx);
        let delay = c.task.capture_delay.round() as u32;
        let (show_cursor, magnifier, snap, quick) = (c.capture.show_cursor, c.region.show_magnifier, c.region.snap_to_windows, c.region.quick_annotate);
        let ent = cx.entity();
        div()
            .flex()
            .flex_col()
            .child(heading(tr("Capture"), t))
            .child(muted(tr("Pick what to capture. Every action can also be bound to a global shortcut."), t))
            .child(section(tr("Screenshot"), t))
            .child(grid(capture, t, cx))
            .child(section(tr("Screen Recording"), t))
            .child(grid(record, t, cx))
            .child(section(tr("Options"), t))
            .child(
                card(None, t)
                    .child(row(
                        tr("Capture Delay"),
                        Some(tr("Wait before capturing (for menus and tooltips)")),
                        segmented(
                            "delay",
                            &[(0u32, tr("None")), (1, tr("1 s")), (3, tr("3 s")), (5, tr("5 s")), (10, tr("10 s"))],
                            &delay,
                            move |v, cx| {
                                AppState::update_config(cx, |c| c.task.capture_delay = v as f32);
                                ent.update(cx, |_, cx| cx.notify());
                            },
                            t,
                        ),
                        t,
                    ))
                    .child(row(tr("Show Mouse Cursor"), None, self.toggle("cursor", show_cursor, |c| c.capture.show_cursor = !c.capture.show_cursor, t), t))
                    .child(row(tr("Magnifier in Region Selection"), None, self.toggle("mag", magnifier, |c| c.region.show_magnifier = !c.region.show_magnifier, t), t))
                    .child(row(tr("Snap Selection to Windows"), None, self.toggle("snap", snap, |c| c.region.snap_to_windows = !c.region.snap_to_windows, t), t))
                    .child(row(
                        tr("Quick Action Toolbar"),
                        Some(tr("Show copy / save / upload / annotate buttons under the selection")),
                        self.toggle("qa", quick, |c| c.region.quick_annotate = !c.region.quick_annotate, t),
                        t,
                    )),
            )
    }

    pub(in crate::ui::main_window) fn page_upload(&self, t: &Theme, cx: &mut Context<Self>) -> gpui::Div {
        use HotkeyAction as A;
        let upload =
            [A::UploadFile, A::UploadFolder, A::UploadClipboard, A::UploadClipboardWithViewer, A::UploadText, A::UploadUrl, A::ShortenUrl, A::DragDropUpload, A::StopUploads];
        let a = t.accent;
        div()
            .flex()
            .flex_col()
            .child(heading(tr("Upload"), t))
            .child(muted(tr("Send files, text and links to your configured destinations."), t))
            .child(section(tr("Actions"), t))
            .child(grid(upload, t, cx))
            .child(section(tr("Drop Zone"), t))
            .child(
                div()
                    .id("page-drop")
                    .h(px(140.0))
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap_2()
                    .rounded(px(t.radius + 4.0))
                    .border_2()
                    .border_dashed()
                    .border_color(with_alpha(t.accent, 0.5))
                    .drag_over::<ExternalPaths>(move |s, _, _, _| s.bg(with_alpha(a, 0.12)))
                    .on_drop(cx.listener(|_, paths: &ExternalPaths, _, cx| crate::pipeline::upload_files(paths.paths().to_vec(), None, cx)))
                    .child(icon("drop", t.accent, 28.0))
                    .child(div().text_sm().child(tr("Drop files here to upload them"))),
            )
    }

    pub(in crate::ui::main_window) fn page_tools(&self, t: &Theme, cx: &mut Context<Self>) -> gpui::Div {
        let mut d = div().flex().flex_col().child(heading(tr("Tools"), t)).child(muted(tr("Every tool can also be bound to a global shortcut."), t));
        for g in crate::menu_model::tool_groups() {
            d = d.child(section(g.name, t)).child(grid(g.tools.into_iter().map(|(_, a)| a), t, cx));
        }
        d
    }
}

/// Tiles that run `actions`.
fn grid(actions: impl IntoIterator<Item = HotkeyAction>, t: &Theme, cx: &App) -> gpui::Div {
    div().flex().flex_wrap().gap_3().children(actions.into_iter().map(|a| action_tile(a, t, cx)))
}

fn tile(id: impl Into<ElementId>, icon_name: &'static str, label: impl Into<SharedString>, hint: Option<String>, t: &Theme) -> gpui::Stateful<gpui::Div> {
    let hover = t.surface_hover;
    let border = t.accent;
    div()
        .id(id)
        .flex()
        .flex_col()
        .gap_2()
        .p_3()
        .w(px(168.0))
        .min_h(px(100.0))
        .rounded(px(t.radius + 4.0))
        .bg(t.surface)
        .border_1()
        .border_color(with_alpha(t.border, 0.6))
        .cursor_pointer()
        .hover(move |s| s.bg(hover).border_color(border))
        .active(|s| s.opacity(0.85))
        .child(icon(icon_name, t.accent, 22.0))
        .child(div().text_sm().font_weight(gpui::FontWeight::MEDIUM).text_color(t.text).child(label.into()))
        .children(hint.map(|h| div().text_xs().text_color(t.text_muted).child(h)))
}

fn section(title: &str, t: &Theme) -> gpui::Div {
    div().pt_4().pb_2().text_xs().font_weight(gpui::FontWeight::SEMIBOLD).text_color(t.text_muted).child(title.to_uppercase())
}

fn action_tile(a: HotkeyAction, t: &Theme, cx: &App) -> gpui::Stateful<gpui::Div> {
    let shortcut = shortcut_for(&a, cx);
    let label = crate::i18n::action_label(&a);
    tile(ElementId::Name(format!("tile-{}", a.id()).into()), action_icon(&a), label, shortcut, t).on_click(move |_, _, cx| {
        AppState::get(cx).commands.send(Command::run(a.clone()));
    })
}
