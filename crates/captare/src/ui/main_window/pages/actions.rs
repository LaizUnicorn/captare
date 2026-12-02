//! Capture, Upload and Tools pages: grids of action tiles.

use crate::i18n::n_;
use crate::ui::main_window::*;

impl MainWindow {
    pub(in crate::ui::main_window) fn page_capture(&self, t: &Theme, cx: &mut Context<Self>) -> gpui::Div {
        use CaptureKind as C;
        use HotkeyAction as A;
        let capture = [
            (A::Capture(C::Region), "region"),
            (A::Capture(C::RegionFreehand), "freehand"),
            (A::Capture(C::WindowPick), "window"),
            (A::Capture(C::ActiveWindow), "window"),
            (A::Capture(C::ActiveMonitor), "monitor"),
            (A::Capture(C::Fullscreen), "fullscreen"),
            (A::Capture(C::LastRegion), "last"),
            (A::ScrollingCapture, "scroll"),
            (A::AutoCapture, "timer"),
            (A::Ocr, "ocr"),
        ];
        let record = [
            (A::ScreenRecord, "record"),
            (A::ScreenRecordGif, "gif"),
            (A::ScreenRecordActiveWindow, "window"),
            (A::ScreenRecordGifActiveWindow, "gif"),
            (A::ScreenRecordFullscreen, "fullscreen"),
            (A::StartScreenRecordLastRegion, "last"),
            (A::ScreenRecordCustomRegion, "region"),
        ];
        let mut grid = div().flex().flex_wrap().gap_3();
        for (a, ic) in capture {
            grid = grid.child(action_tile(a, ic, t, cx));
        }
        let mut rgrid = div().flex().flex_wrap().gap_3();
        for (a, ic) in record {
            rgrid = rgrid.child(action_tile(a, ic, t, cx));
        }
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
            .child(grid)
            .child(section(tr("Screen Recording"), t))
            .child(rgrid)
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
        let mut grid = div().flex().flex_wrap().gap_3();
        for (a, ic) in [
            (A::UploadFile, "file"),
            (A::UploadFolder, "folder"),
            (A::UploadClipboard, "clipboard"),
            (A::UploadText, "text"),
            (A::UploadUrl, "link"),
            (A::ShortenUrl, "link"),
            (A::DragDropUpload, "drop"),
        ] {
            grid = grid.child(action_tile(a, ic, t, cx));
        }
        let a = t.accent;
        div()
            .flex()
            .flex_col()
            .child(heading(tr("Upload"), t))
            .child(muted(tr("Send files, text and links to your configured destinations."), t))
            .child(section(tr("Actions"), t))
            .child(grid)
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
        use HotkeyAction as A;
        let groups: [(&str, Vec<(HotkeyAction, &'static str)>); 4] = [
            (
                n_("Screen"),
                vec![
                    (A::ScreenColorPicker, "color"),
                    (A::ColorPicker, "palette"),
                    (A::Ruler, "ruler"),
                    (A::ClassicRuler, "ruler"),
                    (A::PinToScreen, "pin"),
                    (A::PinToScreenFromClipboard, "clipboard"),
                    (A::PinToScreenFromFile, "pin"),
                    (A::PinToScreenCloseAll, "close"),
                    (A::QrCodeScanScreen, "qr"),
                    (A::QrCodeScanRegion, "qr"),
                    (A::MonitorTest, "test"),
                ],
            ),
            (
                n_("Images"),
                vec![
                    (A::ImageEditor, "edit"),
                    (A::ImageEffects, "effects"),
                    (A::ImageBeautifier, "effects"),
                    (A::ImageViewer, "image"),
                    (A::ImageCombiner, "combine"),
                    (A::ImageSplitter, "split"),
                    (A::ImageThumbnailer, "grid"),
                    (A::ImageResizer, "fit"),
                    (A::ImageConverter, "image"),
                    (A::ImageWatermark, "text"),
                    (A::ImageComparer, "split"),
                    (A::IconConverter, "image"),
                    (A::ImageMetadata, "info"),
                    (A::StripMetadata, "clear"),
                ],
            ),
            (n_("Video"), vec![(A::VideoConverter, "video"), (A::VideoThumbnailer, "grid"), (A::VideoTrimmer, "cut"), (A::AnimatedGifMaker, "gif")]),
            (n_("Other"), vec![(A::QrCode, "qr"), (A::HashChecker, "hash"), (A::DirectoryIndexer, "folder"), (A::ClipboardViewer, "clipboard"), (A::OpenHistory, "history")]),
        ];
        let mut d = div().flex().flex_col().child(heading(tr("Tools"), t));
        for (name, items) in groups {
            let mut grid = div().flex().flex_wrap().gap_3();
            for (a, ic) in items {
                grid = grid.child(action_tile(a, ic, t, cx));
            }
            d = d.child(section(tr(name), t)).child(grid);
        }
        d
    }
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

fn action_tile(a: HotkeyAction, icon_name: &'static str, t: &Theme, cx: &App) -> gpui::Stateful<gpui::Div> {
    let shortcut = shortcut_for(&a, cx);
    let label = crate::i18n::action_label(&a);
    tile(ElementId::Name(format!("tile-{}", a.id()).into()), icon_name, label, shortcut, t).on_click(move |_, _, cx| {
        AppState::get(cx).commands.send(Command::run(a.clone()));
    })
}
