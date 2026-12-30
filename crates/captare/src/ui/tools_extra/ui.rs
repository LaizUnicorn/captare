//! Shared form pieces and the common layout of the extra tool windows.

use super::*;

pub(super) fn fit(b: Bounds<Pixels>, iw: f32, ih: f32) -> Bounds<Pixels> {
    if iw <= 0.0 || ih <= 0.0 {
        return b;
    }
    let s = (f32::from(b.size.width) / iw).min(f32::from(b.size.height) / ih).min(1.0);
    Bounds::centered_at(b.center(), size(px(iw * s), px(ih * s)))
}

pub(super) fn img_size(img: &RenderImage) -> (f32, f32) {
    let s = img.size(0);
    (s.width.0 as f32, s.height.0 as f32)
}

/// A checkerboard-backed, fitted image preview.
pub(super) fn preview_box(img: Option<Arc<RenderImage>>, empty: &'static str, t: &Theme) -> gpui::AnyElement {
    let (c1, c2) = if t.dark { (gpui::rgb(0x2a2d31), gpui::rgb(0x34383d)) } else { (gpui::rgb(0xe6e6e6), gpui::rgb(0xf5f5f5)) };
    match img {
        Some(img) => canvas(
            |_, _, _| {},
            move |b, _, w, _| {
                let (iw, ih) = img_size(&img);
                let r = fit(b, iw, ih);
                w.paint_quad(fill(r, c1));
                let cell = 10.0;
                let mut y = 0.0;
                let mut row = 0;
                while y < f32::from(r.size.height) {
                    let mut x = if row % 2 == 0 { 0.0 } else { cell };
                    while x < f32::from(r.size.width) {
                        let q = Bounds::new(point(r.origin.x + px(x), r.origin.y + px(y)), size(px(cell), px(cell))).intersect(&r);
                        w.paint_quad(fill(q, c2));
                        x += cell * 2.0;
                    }
                    y += cell;
                    row += 1;
                }
                let _ = w.paint_image(b, r, Default::default(), 0.0, img.clone(), 0, false);
            },
        )
        .size_full()
        .into_any_element(),
        None => div().size_full().flex().items_center().justify_center().text_sm().text_color(t.text_muted).child(empty).into_any_element(),
    }
}

impl ExtraView {
    /// Labelled `−  value  +` row; `(min, max, step)` bound and step the value.
    pub(super) fn stepper(
        id: &'static str,
        label: &'static str,
        value: u32,
        (min, max, step): (u32, u32, u32),
        set: fn(&mut ExtraView, u32),
        t: &Theme,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let control = stepper(id, value.to_string(), 64.0, false, t, cx, move |v: &mut ExtraView, dir, _, cx| {
            set(v, if dir < 0 { value.saturating_sub(step).max(min) } else { (value + step).min(max) });
            v.refresh_preview(cx);
            cx.notify();
        });
        row(label, None, control, t)
    }

    pub(super) fn toggle_row(&self, id: &'static str, label: &'static str, on: bool, set: fn(&mut ExtraView, bool), t: &Theme, cx: &mut Context<Self>) -> gpui::Div {
        row(
            label,
            None,
            switch(id, on, t).on_click(cx.listener(move |v, _, _, cx| {
                set(v, !on);
                v.refresh_preview(cx);
                cx.notify();
            })),
            t,
        )
    }

    pub(super) fn file_list(&self, reorder: bool, t: &Theme, cx: &mut Context<Self>) -> gpui::AnyElement {
        if self.files.is_empty() {
            return muted(tr("No files added yet"), t).into_any_element();
        }
        let mut list = div().id("files").flex().flex_col().flex_none().gap_0p5().max_h(px(220.0));
        for (i, f) in self.files.iter().enumerate() {
            let name = f.file_name().unwrap_or_default().to_string_lossy().into_owned();
            let mut r = div()
                .flex()
                .items_center()
                .gap_2()
                .px_2()
                .py_0p5()
                .rounded_md()
                .bg(t.surface)
                .child(div().w(px(28.0)).text_xs().text_color(t.text_muted).child(format!("{}", i + 1)))
                .child(div().flex_1().min_w_0().truncate().text_sm().child(name));
            if reorder {
                r = r
                    .child(button(ElementId::Name(format!("dn-{i}").into()), "↓", ButtonKind::Ghost, t).on_click(cx.listener(move |v, _, _, cx| {
                        if i + 1 < v.files.len() {
                            v.files.swap(i, i + 1);
                            cx.notify();
                        }
                    })))
                    .child(button(ElementId::Name(format!("up-{i}").into()), "↑", ButtonKind::Ghost, t).on_click(cx.listener(move |v, _, _, cx| {
                        if i > 0 {
                            v.files.swap(i, i - 1);
                            cx.notify();
                        }
                    })));
            }
            r = r.child(icon_button("close", tr("Remove"), t).id(ElementId::Name(format!("rm-{i}").into())).on_click(cx.listener(move |v, _, _, cx| {
                if i < v.files.len() {
                    v.files.remove(i);
                    v.files_changed(cx);
                    cx.notify();
                }
            })));
            list = list.child(r);
        }
        crate::ui::scroll::scrolls("files-bar", list).into_any_element()
    }

    pub(super) fn files_header(&self, label: &'static str, t: &Theme, cx: &mut Context<Self>) -> gpui::Div {
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_2()
            .child(icon_text_button("add-files", "plus", label, ButtonKind::Normal, t).on_click(cx.listener(|v, _, _, cx| v.pick(Pick::Inputs, cx))))
            .when(!self.files.is_empty(), |d| {
                d.child(button("clear-files", tr("Clear"), ButtonKind::Ghost, t).on_click(cx.listener(|v, _, _, cx| {
                    v.files.clear();
                    v.files_changed(cx);
                    cx.notify();
                })))
            })
            .child(div().flex_1())
            .child(muted(trn!("{n} file", "{n} files", self.files.len()), t))
    }

    pub(super) fn output_row(&self, t: &Theme, cx: &mut Context<Self>) -> gpui::Div {
        let label = self.out_dir.as_ref().map(|d| d.display().to_string()).unwrap_or_else(|| tr("Same folder as each original").into());
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_2()
            .child(icon_text_button("out-dir", "folder", tr("Output Folder…"), ButtonKind::Normal, t).on_click(cx.listener(|v, _, _, cx| v.pick(Pick::OutDir, cx))))
            .when(self.out_dir.is_some(), |d| {
                d.child(icon_button("close", tr("Use Original Folders"), t).on_click(cx.listener(|v, _, _, cx| {
                    v.out_dir = None;
                    cx.notify();
                })))
            })
            .child(div().flex_1().min_w_0().truncate().text_sm().text_color(t.text_muted).child(label))
    }

    pub(super) fn run_button(&self, id: &'static str, label: &'static str, t: &Theme, cx: &mut Context<Self>, f: fn(&mut ExtraView, &mut Context<ExtraView>)) -> gpui::Div {
        div()
            .flex()
            .gap_2()
            .items_center()
            .child(button(id, label, ButtonKind::Primary, t).on_click(cx.listener(move |v, _, _, cx| f(v, cx))))
            .when(self.busy, |d| d.child(button("cancel-job", tr("Cancel"), ButtonKind::Danger, t).on_click(cx.listener(|v, _, _, _| v.cancel.store(true, Ordering::Relaxed)))))
    }

    pub(super) fn format_picker(&self, t: &Theme, cx: &mut Context<Self>, with_ico: bool) -> gpui::Div {
        let ent = cx.entity();
        let mut opts: Vec<(ConvFormat, &'static str)> = vec![
            (ConvFormat::Img(ImageFormat::Png), "PNG"),
            (ConvFormat::Img(ImageFormat::Jpeg), "JPEG"),
            (ConvFormat::Img(ImageFormat::Webp), "WebP"),
            (ConvFormat::Img(ImageFormat::Bmp), "BMP"),
            (ConvFormat::Img(ImageFormat::Tiff), "TIFF"),
            (ConvFormat::Img(ImageFormat::Gif), "GIF"),
        ];
        if with_ico {
            opts.push((ConvFormat::Ico, "ICO"));
        }
        row(
            tr("Format"),
            None,
            segmented(
                "conv-format",
                &opts,
                &self.conv,
                move |f, cx| {
                    ent.update(cx, |v, cx| {
                        v.conv = f;
                        v.keep_format = false;
                        cx.notify();
                    })
                },
                t,
            ),
            t,
        )
    }

    fn gif_quality_row(&self, now: GifQuality, set: fn(&mut ExtraView, GifQuality), t: &Theme, cx: &mut Context<Self>) -> gpui::Div {
        let ent = cx.entity();
        let pick = move |q, cx: &mut App| {
            ent.update(cx, |v, cx| {
                set(v, q);
                cx.notify();
            })
        };
        row(tr("Color Quality"), None, segmented("gif-quality", &GifQuality::choices(), &now, pick, t), t)
    }

    fn convert_card(&mut self, t: &Theme, window: &mut Window, cx: &mut Context<Self>) -> gpui::Div {
        use captare_core::config::PngCompression as Png;
        let (name, field) = edited_text_field(ElementId::Name("conv-name".into()), &self.o.convert.name, ORIGINAL.into(), window, cx);
        if let Some(name) = name {
            self.o.convert.name = name;
        }
        let o = self.o.convert.clone();
        let format = match self.conv {
            ConvFormat::Img(f) => Some(f),
            ConvFormat::Ico => None,
        };
        let opaque = matches!(format, Some(ImageFormat::Jpeg | ImageFormat::Bmp));
        let ent = cx.entity();
        let compress = move |c, cx: &mut App| {
            ent.update(cx, |v, cx| {
                v.o.convert.png = c;
                cx.notify();
            })
        };
        let mut colors = div().flex().gap_1();
        for (c, name) in WM_COLORS {
            colors = colors.child(
                color_swatch(ElementId::Name(format!("bg-{c:x}").into()), gpui::rgb(*c), 22.0, true, if *c == o.background { t.accent } else { t.border }).tooltip(tooltip_text(tr(name))).on_click(
                    cx.listener(move |v, _, _, cx| {
                        v.o.convert.background = *c;
                        cx.notify();
                    }),
                ),
            );
        }
        card(Some(tr("Convert To")), t)
            .child(self.format_picker(t, cx, true))
            .when(format == Some(ImageFormat::Jpeg), |d| d.child(Self::stepper("q", tr("JPEG Quality"), o.quality, (1, 100, 5), |v, n| v.o.convert.quality = n, t, cx)))
            .when(format == Some(ImageFormat::Png), |d| {
                let levels = [(Png::Fast, tr("Fast")), (Png::Default, tr("Normal")), (Png::Best, tr("Smallest File"))];
                d.child(row(tr("PNG Compression"), None, segmented("png-level", &levels, &o.png, compress, t), t))
            })
            .when(format == Some(ImageFormat::Gif), |d| d.child(self.gif_quality_row(o.gif_quality, |v, q| v.o.convert.gif_quality = q, t, cx)))
            .when(!opaque, |d| d.child(self.toggle_row("alpha", tr("Keep Transparency"), o.transparency, |v, b| v.o.convert.transparency = b, t, cx)))
            .when(opaque || !o.transparency, |d| d.child(row(tr("Background"), Some(tr("Behind the see-through parts of a picture")), colors, t)))
            .child(row(tr("File Name"), Some(tr("$filename is the picture's own name")), div().w(px(220.0)).child(field), t))
            .child(self.output_row(t, cx))
            .child(muted(tr("ICO output contains 16, 32, 48 and 256 px sizes. Existing files are never overwritten."), t))
    }

    pub(super) fn body(&mut self, window: &mut Window, cx: &mut Context<Self>) -> gpui::AnyElement {
        let t = Theme::get(cx).clone();
        match self.tool {
            ExtraTool::ImageResizer => {
                let ent = cx.entity();
                let mode = self.resize_mode;
                let mut c = card(Some(tr("Size")), &t).child(row(
                    tr("Resize By"),
                    None,
                    segmented(
                        "rmode",
                        &[(ResizeMode::Percent, tr("Percentage")), (ResizeMode::Pixels, tr("Pixels"))],
                        &mode,
                        move |m, cx| {
                            ent.update(cx, |v, cx| {
                                v.resize_mode = m;
                                cx.notify();
                            })
                        },
                        &t,
                    ),
                    &t,
                ));
                c = match mode {
                    ResizeMode::Percent => c.child(Self::stepper("pct", tr("Percentage"), self.percent, (1, 1000, 5), |v, n| v.percent = n, &t, cx)),
                    ResizeMode::Pixels => c
                        .child(Self::stepper("w", tr("Width (px)"), self.width, (1, 16384, 10), |v, n| v.width = n, &t, cx))
                        .child(Self::stepper("h", tr("Height (px)"), self.height, (1, 16384, 10), |v, n| v.height = n, &t, cx))
                        .child(self.toggle_row("keep", tr("Keep Aspect Ratio (fit inside)"), self.keep_aspect, |v, b| v.keep_aspect = b, &t, cx)),
                };
                c = c.child(self.toggle_row("shrink", tr("Only Shrink, Never Enlarge"), self.only_shrink, |v, b| v.only_shrink = b, &t, cx));
                let out = card(Some(tr("Output")), &t)
                    .child(self.toggle_row("keepfmt", tr("Keep Original Format"), self.keep_format, |v, b| v.keep_format = b, &t, cx))
                    .when(!self.keep_format, |d| d.child(self.format_picker(&t, cx, false)))
                    .child(Self::stepper("q", tr("JPEG Quality"), self.quality, (1, 100, 5), |v, n| v.quality = n, &t, cx))
                    .child(self.output_row(&t, cx))
                    .child(muted(tr("Files are saved as <name>_resized.<ext>; originals are never replaced."), &t));
                div()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(self.files_header(tr("Add Images…"), &t, cx))
                    .child(self.file_list(false, &t, cx))
                    .child(c)
                    .child(out)
                    .child(self.run_button("run", tr("Resize"), &t, cx, |v, cx| v.run_batch(cx)))
                    .into_any_element()
            }
            ExtraTool::ImageConverter => div()
                .flex()
                .flex_col()
                .gap_3()
                .child(self.files_header(tr("Add Images…"), &t, cx))
                .child(self.file_list(false, &t, cx))
                .child(self.convert_card(&t, window, cx))
                .child(self.run_button("run", tr("Convert"), &t, cx, |v, cx| v.run_batch(cx)))
                .into_any_element(),
            ExtraTool::StripMetadata => div()
                .flex()
                .flex_col()
                .gap_3()
                .child(muted(tr("Removes EXIF, GPS, camera and text metadata. JPEG, PNG, WebP, HEIC, AVIF and TIFF keep their exact picture; other types are re-encoded. Clean copies are saved as <name>_clean.<ext>."), &t))
                .child(self.files_header(tr("Add Images…"), &t, cx))
                .child(self.file_list(false, &t, cx))
                .child(card(None, &t).child(self.output_row(&t, cx)))
                .child(self.run_button("run", tr("Strip Metadata"), &t, cx, |v, cx| v.run_batch(cx)))
                .into_any_element(),
            ExtraTool::ImageWatermark => self.watermark_ui(&t, window, cx),
            ExtraTool::ImageBeautifier => self.beautifier_ui(&t, cx),
            ExtraTool::ImageComparer => self.comparer_ui(&t, cx),
            ExtraTool::IconConverter => self.icon_ui(&t, cx),
            ExtraTool::ImageMetadata => self.metadata_ui(&t, cx),
            ExtraTool::AnimatedGifMaker => div()
                .flex()
                .flex_col()
                .gap_3()
                .child(self.files_header(tr("Add Frames…"), &t, cx))
                .child(self.file_list(true, &t, cx))
                .child(
                    card(Some(tr("Animation")), &t)
                        .child(Self::stepper("delay", tr("Frame Delay (ms)"), self.o.gif.delay, (20, 60000, 50), |v, n| v.o.gif.delay = n, &t, cx))
                        .child(Self::stepper("scale", tr("Scale (%)"), self.o.gif.scale, (5, 400, 5), |v, n| v.o.gif.scale = n, &t, cx))
                        .child(self.toggle_row("loop", tr("Loop Forever"), self.o.gif.forever, |v, b| v.o.gif.forever = b, &t, cx))
                        .when(!self.o.gif.forever, |d| d.child(Self::stepper("plays", tr("Times to Play"), self.o.gif.plays, (1, 1000, 1), |v, n| v.o.gif.plays = n, &t, cx)))
                        .child(self.gif_quality_row(self.o.gif.quality, |v, q| v.o.gif.quality = q, &t, cx))
                        .child(muted(tr("Frames are fitted into the first frame's size, centered, in list order."), &t)),
                )
                .child(self.run_button("run", tr("Create GIF…"), &t, cx, |v, cx| v.make_gif(cx)))
                .into_any_element(),
            ExtraTool::VideoTrimmer => self.trimmer_ui(&t, cx),
            ExtraTool::ClassicRuler => div().into_any_element(),
        }
    }

    pub(super) fn side_panel(&self, t: &Theme) -> gpui::Stateful<gpui::Div> {
        div().id("side").w(px(320.0)).flex_none().h_full().p_3().flex().flex_col().gap_3().bg(t.bg_alt).border_l_1().border_color(t.border)
    }
}
