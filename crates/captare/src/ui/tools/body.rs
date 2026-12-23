//! The per-tool body of the tool window, and its small form helpers.

use super::options::{Options, named};
use super::*;
use crate::i18n::n_;

impl ToolView {
    pub(super) fn body(&mut self, window: &mut Window, cx: &mut Context<Self>) -> gpui::AnyElement {
        let t = Theme::get(cx).clone();
        match self.tool {
            Tool::UploadText => div()
                .flex()
                .flex_col()
                .gap_3()
                .size_full()
                .child(self.area(&self.text.clone(), tr("Paste or Type Text to Upload"), &t))
                .child(div().flex().gap_2().justify_end().child(button("up", tr("Upload"), ButtonKind::Primary, &t).on_click(cx.listener(|v, _, w, cx| {
                    let text = v.text_of(&v.text, cx);
                    // Uploads turned off meanwhile: the window stays, and the text with it.
                    if !text.trim().is_empty() && !pipeline::uploads_off(cx) {
                        pipeline::upload_text(text, v.workflow.clone(), cx);
                        w.remove_window();
                    }
                }))))
                .into_any_element(),
            Tool::TextResult => {
                let text = self.s.result.clone();
                let text2 = text.clone();
                div()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .size_full()
                    .child(heading(self.s.title.clone(), &t))
                    .child(
                        crate::ui::scroll::scrolls("result-bar", div()
                            .id("result-scroll")
                            .flex_1()
                            .p_3()
                            .rounded_md()
                            .bg(t.surface)
                            .border_1()
                            .border_color(t.border)
                            .text_sm()
                            .font_family("monospace")
                            .child(if text.is_empty() { tr("(no text)").to_string() } else { breakable(&text) })),
                    )
                    .child(
                        div()
                            .flex()
                            .gap_2()
                            .justify_end()
                            .when(pipeline::url_like(text.trim()), |d| {
                                let u = text.trim().to_string();
                                d.child(icon_text_button("open", "open", tr("Open Link"), ButtonKind::Normal, &t).on_click(move |_, _, cx| {
                                    AppState::get(cx).commands.send(crate::command::Command::OpenUrl { url: u.clone() });
                                }))
                            })
                            .child({
                                let workflow = self.workflow.clone();
                                icon_text_button("upl", "upload", tr("Upload"), ButtonKind::Normal, &t).when(crate::state::AppState::config(cx).upload.disabled, |b| b.opacity(0.4)).on_click(move |_, _, cx| pipeline::upload_text(text2.clone(), workflow.clone(), cx))
                            })
                            .child(icon_text_button("cp", "copy", tr("Copy"), ButtonKind::Primary, &t).on_click(move |_, _, cx| {
                                let s = text.clone();
                                cx.background_spawn(async move { crate::trail::failed("cannot copy the text", captare_capture::clipboard::set_text(s)) }).detach();
                            })),
                    )
                    .into_any_element()
            }
            Tool::UploadUrl | Tool::ShortenUrl => {
                let shorten = self.tool == Tool::ShortenUrl;
                let field = self.line(&self.text.clone(), "https://…", &t);
                div()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(muted(if shorten { tr("Shorten a link with your configured URL shortener.") } else { tr("Download a file from the web and upload it to your file host.") }, &t))
                    .child(field)
                    .child(div().flex().items_center().gap_2().justify_end().children(if shorten { None } else { self.job_controls(&t, cx) }).child(button("go", if shorten { tr("Shorten") } else { tr("Upload") }, ButtonKind::Primary, &t).on_click(cx.listener(
                        move |v, _, _, cx| {
                            let url = v.text_of(&v.text, cx).trim().to_string();
                            if !pipeline::url_like(&url) {
                                v.s.status = tr("Enter an http(s) URL").into();
                                cx.notify();
                                return;
                            }
                            if shorten {
                                v.shorten(url, cx);
                            } else {
                                v.download_upload(url, cx);
                            }
                        },
                    ))))
                    .when(!self.s.result.is_empty(), |d| {
                        let r = self.s.result.clone();
                        d.child(card(Some(tr("Result")), &t).child(div().flex().items_center().gap_2().child(div().flex_1().min_w_0().text_sm().child(breakable(&r))).child(
                            icon_button("copy", tr("Copy"), &t).on_click(move |_, _, cx| {
                                let s = r.clone();
                                cx.background_spawn(async move { crate::trail::failed("cannot copy the text", captare_capture::clipboard::set_text(s)) }).detach();
                            }),
                        )))
                    })
                    .into_any_element()
            }
            Tool::DropZone => div()
                .id("drop")
                .size_full()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap_2()
                .rounded_xl()
                .border_2()
                .border_dashed()
                .border_color(with_alpha(t.accent, 0.7))
                .bg(with_alpha(t.accent, 0.06))
                .drag_over::<ExternalPaths>({
                    let a = t.accent;
                    move |s, _, _, _| s.bg(with_alpha(a, 0.18))
                })
                .on_drop(cx.listener(|v, paths: &ExternalPaths, _, cx| {
                    pipeline::upload_dropped(paths, v.workflow.clone(), cx);
                }))
                .child(icon("drop", t.accent, 40.0))
                .child(div().px_3().text_center().text_color(t.text).child(tr("Drop files here to upload")))
                .child(muted(tr("They go to your configured image / file host"), &t).px_3().text_center())
                .into_any_element(),
            Tool::ColorPicker => self.color_picker(&t, window, cx),
            Tool::Recognized => self.recognized(&t, cx),
            Tool::QrCode => {
                #[cfg(debug_assertions)]
                if let Some(t) = crate::debug_hooks::value(crate::debug_hooks::TEXT)
                    && self.text_of(&self.text, cx).is_empty()
                    && self.s.result.is_empty()
                {
                    self.s.result = t;
                }
                if !self.s.result.is_empty() && self.text_of(&self.text, cx).is_empty() {
                    let r = std::mem::take(&mut self.s.result);
                    self.set_text(&self.text.clone(), &r, cx);
                }
                let img = self.s.image.clone();
                let raw = self.s.image_raw.clone();
                let raw2 = raw.clone();
                div()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .size_full()
                    .child(self.line(&self.text.clone(), tr("Text or URL to Encode"), &t))
                    .child(
                        div().flex_1().flex().items_center().justify_center().rounded_md().bg(gpui::rgb(0xffffff)).child(match img {
                            Some(img) => canvas(
                                |_, _, _| {},
                                move |b, _, w, _| {
                                    let s = b.size.width.min(b.size.height) - px(16.0);
                                    let r = Bounds::centered_at(b.center(), size(s, s));
                                    let _ = w.paint_image(b, r, Default::default(), 0.0, img.clone(), 0, false);
                                },
                            )
                            .size_full()
                            .into_any_element(),
                            None => div().text_color(gpui::rgb(0x777777)).child(tr("Type something to generate a QR code")).into_any_element(),
                        }),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap_2()
                            .child(icon_text_button("dec", "search", tr("Decode from Image…"), ButtonKind::Normal, &t).on_click(cx.listener(|v, _, _, cx| v.decode_qr_file(cx))))
                            .child(icon_text_button("scan", "qr", tr("Scan Screen"), ButtonKind::Normal, &t).on_click(|_, _, cx| scan_screen_qr(cx)))
                            .child(div().flex_1())
                            .child(icon_button("copy", tr("Copy Image"), &t).when(raw.is_none(), |b| b.opacity(0.4)).on_click(move |_, _, cx| {
                                let Some(img) = raw.clone() else { return };
                                cx.spawn(async move |cx| {
                                    if let Err(e) = cx.background_spawn(async move { captare_image::encode::encode_png(&img).and_then(captare_capture::clipboard::set_image_png) }).await {
                                        cx.update(|cx| pipeline::error(tr("Copy failed"), &e, cx));
                                    }
                                })
                                .detach();
                            }))
                            .child(icon_button("save", tr("Save / Upload…"), &t).when(raw2.is_none(), |b| b.opacity(0.4)).on_click(move |_, _, cx| {
                                if let Some(img) = raw2.clone() {
                                    process(img.as_ref().clone(), cx);
                                }
                            })),
                    )
                    .into_any_element()
            }
            Tool::HashChecker => {
                let algs = Algorithm::all();
                let opts: Vec<(usize, &'static str)> = algs.iter().enumerate().map(|(i, a)| (i, a.name())).collect();
                let ent = cx.entity();
                let expected = self.text_of(&self.text, cx);
                let two = self.s.two_files;
                let verdict = (!two && !expected.trim().is_empty() && !self.s.result.is_empty()).then(|| match captare_tools::hash::compare(&expected, &self.s.result) {
                    true => badge(tr("✓ Hashes match"), t.success),
                    false if !captare_tools::hash::same_length(&expected, &self.s.result) => badge(tr("The expected hash is of another type: choose its algorithm"), t.warning),
                    false => badge(tr("✗ Hashes differ"), t.danger),
                });
                let verdict = verdict.or_else(|| {
                    (two && !self.s.result.is_empty() && !self.s.second_hash.is_empty()).then(|| {
                        if self.s.result == self.s.second_hash { badge(tr("✓ The files are the same"), t.success) } else { badge(tr("✗ The files differ"), t.danger) }
                    })
                });
                let second = self.s.second.as_ref().map_or(tr("Nothing Selected").to_string(), |p| p.display().to_string());
                let set_second = |v: &mut ToolView, f: Option<PathBuf>| {
                    v.s.second = f;
                    v.s.input_changed();
                };
                div()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(self.file_row(n_("Choose File…"), false, &[], &t, cx))
                    .when(two, |d| {
                        let pick = icon_text_button("second", "file", tr("Choose Second File…"), ButtonKind::Normal, &t).on_click(cx.listener(move |v, _, _, cx| v.choose(tr("Choose"), false, &[], set_second, cx)));
                        d.child(div().flex().items_center().gap_3().child(pick).child(div().flex_1().min_w_0().truncate().text_sm().text_color(t.text_muted).child(second)))
                    })
                    .child(self.choice("with", tr("Compare With"), &[(false, tr("A Hash")), (true, tr("Another File"))], &two, |v, b| {
                        v.s.two_files = b;
                        v.s.input_changed();
                    }, &t, cx))
                    .child(segmented(
                        "alg",
                        &opts,
                        &self.s.algorithm,
                        move |i, cx| {
                            ent.update(cx, |v, cx| {
                                v.s.algorithm = i;
                                v.s.input_changed();
                                cx.notify();
                            })
                        },
                        &t,
                    ).self_start())
                    .child(div().flex().items_center().gap_2().child(button("calc", tr("Compute"), ButtonKind::Primary, &t).on_click(cx.listener(|v, _, _, cx| v.run_main(cx)))).children(self.job_controls(&t, cx)))
                    .when(!self.s.result.is_empty(), |d| {
                        let hashes = [("copy", self.s.result.clone()), ("copy-second", self.s.second_hash.clone())];
                        d.child(card(Some(tr("Hash")), &t).children(hashes.into_iter().filter(|(_, h)| !h.is_empty()).map(|(id, h)| {
                            div().flex().items_center().gap_2().child(div().flex_1().min_w_0().text_sm().font_family("monospace").child(breakable(&h))).child(
                                icon_button("copy", tr("Copy"), &t).id(id).on_click(move |_, _, cx| {
                                    let s = h.clone();
                                    cx.background_spawn(async move { crate::trail::failed("cannot copy the text", captare_capture::clipboard::set_text(s)) }).detach();
                                }),
                            )
                        })))
                    })
                    .when(!two, |d| d.child(self.line(&self.text.clone(), tr("Paste the Expected Hash to Compare"), &t)))
                    .children(verdict)
                    .into_any_element()
            }
            Tool::Combiner => {
                let form = self.combiner_ui(&t, cx);
                self.form(form, tr("Combine"), &t, cx)
            }
            Tool::Splitter => div()
                .flex()
                .flex_col()
                .gap_3()
                .child(self.file_row(n_("Choose Image…"), false, IMAGE_FILTER, &t, cx))
                .child(self.stepper(n_("Rows"), self.s.rows, 1, 50, |v, n| v.s.rows = n, &t, cx))
                .child(self.stepper(n_("Columns"), self.s.cols, 1, 50, |v, n| v.s.cols = n, &t, cx))
                .child(self.folder_row(&self.s.second, |v, f| v.s.second = f, &t, cx))
                .child(div().flex().items_center().gap_2().child(button("go", tr("Split"), ButtonKind::Primary, &t).on_click(cx.listener(|v, _, _, cx| v.run_main(cx)))).children(self.job_controls(&t, cx)))
                .into_any_element(),
            Tool::Thumbnailer => {
                let form = self.thumbs_ui(&t, cx);
                self.form(form, tr("Create Thumbnails"), &t, cx)
            }
            Tool::VideoConverter => {
                use captare_tools::video::ConvertPreset;
                let presets = ConvertPreset::all();
                let opts: Vec<(usize, &'static str)> = presets.iter().enumerate().map(|(i, p)| (i, tr(p.name()))).collect();
                let ent = cx.entity();
                let (now, preset) = (self.s.video, presets[self.s.preset]);
                let view = cx.entity();
                let options = |id: &'static str, label: &'static str, opts: &[(VideoQuality, &'static str)]| {
                    let ent = view.clone();
                    let set = move |q, cx: &mut App| {
                        ent.update(cx, |v: &mut ToolView, cx| {
                            v.s.video = q;
                            cx.notify();
                        })
                    };
                    row(label, None, segmented(id, opts, &now, set, &t), &t)
                };
                let quality = [(30, tr("Small File")), (23, tr("Normal")), (18, tr("High")), (12, tr("Very High"))].map(|(quality, n)| (VideoQuality { quality, ..now }, n));
                let widths = [(None, tr("Original")), (Some(3840), "3840"), (Some(1920), "1920"), (Some(1280), "1280"), (Some(854), "854"), (Some(480), "480")].map(|(width, n)| (VideoQuality { width, ..now }, n));
                let rates = [(None, tr("Original")), (Some(60), "60"), (Some(30), "30"), (Some(24), "24"), (Some(15), "15"), (Some(10), "10")].map(|(fps, n)| (VideoQuality { fps, ..now }, n));
                div()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(self.file_row(n_("Choose Video…"), false, VIDEO_FILTER, &t, cx))
                    .child(div().flex().flex_wrap().gap_1().child(segmented(
                        "preset",
                        &opts,
                        &self.s.preset,
                        move |i, cx| {
                            ent.update(cx, |v, cx| {
                                v.s.preset = i;
                                cx.notify();
                            })
                        },
                        &t,
                    )))
                    .when(preset.has_quality(), |d| d.child(options("video-quality", tr("Quality"), &quality)))
                    .when(!preset.is_audio(), |d| d.child(options("video-width", tr("Width (px)"), &widths)).child(options("video-fps", tr("Frames per Second"), &rates)))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(button("go", tr("Convert"), ButtonKind::Primary, &t).on_click(cx.listener(|v, _, _, cx| v.run_main(cx))))
                            .children(self.job_controls(&t, cx)),
                    )
                    .into_any_element()
            }
            Tool::VideoThumbnailer => {
                let form = self.sheet_ui(&t, cx);
                self.form(form, if self.o.sheet.separate { tr("Save Pictures") } else { tr("Create Contact Sheet") }, &t, cx)
            }
            Tool::DirectoryIndexer => {
                let form = self.index_ui(&t, cx);
                div()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .size_full()
                    .child(self.form(form, tr("Create Index"), &t, cx))
                    .when(!self.s.result.is_empty(), |d| {
                        let p = PathBuf::from(&self.s.result);
                        let p2 = p.clone();
                        let p3 = p.clone();
                        d.child(
                            div()
                                .flex()
                                .gap_2()
                                .child(
                                    button("open", tr("Open"), ButtonKind::Normal, &t)
                                        .on_click(move |_, _, cx| AppState::get(cx).commands.send(crate::command::Command::OpenPath { path: p.clone() })),
                                )
                                .child(button("save", tr("Save As…"), ButtonKind::Normal, &t).on_click(move |_, _, cx| {
                                    let src = p2.clone();
                                    cx.spawn(async move |cx| {
                                        let r = cx
                                            .background_spawn(async move {
                                                let name = src.file_name().unwrap_or_default().to_string_lossy().into_owned();
                                                let dst = crate::ui::dialogs::save_file_dialog(tr("Save Index"), &name, &[]).map_err(|e| (tr("File dialog failed"), e))?;
                                                match dst {
                                                    Some(dst) => std::fs::read(&src).map_err(anyhow::Error::from).and_then(|b| Ok(captare_core::fsutil::replace(&dst, &b)?)).map_err(|e| (tr("Save failed"), e)),
                                                    None => Ok(()),
                                                }
                                            })
                                            .await;
                                        if let Err((title, e)) = r {
                                            cx.update(|cx| pipeline::error(title, &e, cx));
                                        }
                                    })
                                    .detach();
                                }))
                                .child(button("upload", tr("Upload"), ButtonKind::Primary, &t).when(crate::state::AppState::config(cx).upload.disabled, |b| b.opacity(0.4)).on_click(move |_, _, cx| pipeline::upload_files(vec![p3.clone()], None, cx))),
                        )
                    })
                    .into_any_element()
            }
            Tool::ClipboardViewer => {
                let img = self.s.image.clone();
                div()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .size_full()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(muted(self.s.status.clone(), &t))
                            .child(div().flex_1())
                            .child(icon_text_button("refresh", "last", tr("Refresh"), ButtonKind::Normal, &t).on_click(cx.listener(|v, _, _, cx| v.refresh_clipboard(cx))))
                            .child(icon_text_button("upc", "upload", tr("Upload"), ButtonKind::Primary, &t).when(crate::state::AppState::config(cx).upload.disabled, |b| b.opacity(0.4)).on_click(cx.listener(|v, _, _, cx| match v.s.clipboard.clone() {
                                // What is shown, not what was copied since.
                                Some(c) => pipeline::upload_content(Ok(c), v.workflow.clone(), cx),
                                None => pipeline::upload_clipboard(v.workflow.clone(), cx),
                            }))),
                    )
                    .child(match img {
                        Some(img) => canvas(
                            |_, _, _| {},
                            move |b, _, w, _| {
                                let s = img.size(0);
                                let (iw, ih) = (s.width.0 as f32, s.height.0 as f32);
                                let sc = (f32::from(b.size.width) / iw).min(f32::from(b.size.height) / ih).min(1.0);
                                let r = Bounds::centered_at(b.center(), size(px(iw * sc), px(ih * sc)));
                                let _ = w.paint_image(b, r, Default::default(), 0.0, img.clone(), 0, false);
                            },
                        )
                        .flex_1()
                        .into_any_element(),
                        None => crate::ui::scroll::scrolls("clip-bar", div()
                            .id("clip-text")
                            .flex_1()
                            .p_3()
                            .rounded_md()
                            .bg(t.surface)
                            .border_1()
                            .border_color(t.border)
                            .text_sm()
                            .font_family("monospace")
                            .child(breakable(&self.s.result))).into_any_element(),
                    })
                    .into_any_element()
            }
        }
    }

    /// The tool's main action (its primary button).
    pub(super) fn run_main(&mut self, cx: &mut Context<Self>) {
        if matches!(self.tool, Tool::HashChecker | Tool::Splitter | Tool::Thumbnailer | Tool::VideoConverter | Tool::VideoThumbnailer | Tool::DirectoryIndexer) && self.s.files.is_empty() {
            self.s.status = if self.tool == Tool::DirectoryIndexer { tr("Choose a folder first") } else { tr("Choose a file first") }.into();
            return cx.notify();
        }
        match self.tool {
            Tool::HashChecker => {
                let f = self.s.files[0].clone();
                let alg = Algorithm::all()[self.s.algorithm];
                let second = self.s.second.clone().filter(|_| self.s.two_files);
                if self.s.two_files && second.is_none() {
                    self.s.status = tr("Choose a second file first").into();
                    return cx.notify();
                }
                self.job_with_progress(
                    cx,
                    move |cancel, p| {
                        let size = |f: &Path| std::fs::metadata(f).map(|m| m.len()).unwrap_or(0);
                        let first = size(&f);
                        let all = first + second.as_deref().map_or(0, size);
                        let hash = captare_tools::hash::hash_file(alg, &f, &|done, _| set_progress(&p, done, all), &cancel)?;
                        let other = second.map(|s| captare_tools::hash::hash_file(alg, &s, &|done, _| set_progress(&p, first + done, all), &cancel)).transpose()?;
                        Ok((hash, other.unwrap_or_default()))
                    },
                    |v, (hash, other), _| (v.s.result, v.s.second_hash) = (hash, other),
                );
            }
            Tool::Combiner => {
                let files = self.s.files.clone();
                if files.len() < 2 {
                    self.s.status = tr("Add at least two images").into();
                    return cx.notify();
                }
                let o = self.o.combine.clone();
                self.job_with_progress(
                    cx,
                    move |cancel, p| {
                        Options::keep(|all| all.combine = o.clone());
                        let mut imgs = Vec::with_capacity(files.len());
                        for (i, f) in files.iter().enumerate() {
                            if cancel.load(Ordering::Relaxed) {
                                anyhow::bail!("cancelled");
                            }
                            imgs.push(captare_image::encode::open(f)?);
                            set_progress(&p, i as u64 + 1, files.len() as u64 + 1);
                        }
                        use captare_image::tools::{Align as To, Orientation, combine_wrapped};
                        let align = match o.align {
                            options::Align::Start => To::Start,
                            options::Align::Center => To::Center,
                            options::Align::End => To::End,
                        };
                        let direction = if o.stacked { Orientation::Vertical } else { Orientation::Horizontal };
                        combine_wrapped(&imgs, direction, align, o.spacing, o.wrap, o.background.color(imgs.first()))
                    },
                    |v, img, cx| {
                        v.s.status = trf!("Combined into {width} × {height}", width = img.width(), height = img.height());
                        process(img, cx)
                    },
                );
            }
            Tool::Splitter => {
                let f = self.s.files[0].clone();
                let (r, c, folder) = (self.s.rows, self.s.cols, self.s.second.clone());
                self.job_with_progress(
                    cx,
                    move |cancel, p| {
                        let img = captare_image::encode::open(&f)?;
                        let tiles = captare_image::tools::split(&img, r, c);
                        let stem = f.file_stem().unwrap_or_default().to_string_lossy().into_owned();
                        // A new folder each run, so tiles of an earlier split never mix in.
                        let dir = create_unique_dir(&folder.as_deref().or(f.parent()).unwrap_or(std::path::Path::new(".")).join(format!("{stem}_tiles")))?;
                        for (i, t) in tiles.iter().enumerate() {
                            if cancel.load(Ordering::Relaxed) {
                                anyhow::bail!("cancelled");
                            }
                            let png = captare_image::encode::encode_png(t)?;
                            captare_core::fsutil::write_unique(&dir.join(format!("{stem}_{:03}.png", i + 1)), &png)?;
                            set_progress(&p, i as u64 + 1, tiles.len() as u64);
                        }
                        Ok((tiles.len(), dir))
                    },
                    |v, (n, dir), cx| {
                        v.s.status = trn!("Saved {n} tile to {folder}", "Saved {n} tiles to {folder}", n, folder = dir.display());
                        reveal(dir, cx);
                    },
                );
            }
            Tool::Thumbnailer => {
                let files = self.s.files.clone();
                let o = self.o.thumbs.clone();
                let beside = o.folder.is_none();
                self.job_with_progress(
                    cx,
                    move |cancel, p| {
                        Options::keep(|all| all.thumbs = o.clone());
                        if let Some(d) = &o.folder {
                            captare_core::fsutil::ensure_dir(d, 0o755)?;
                        }
                        let mut n = 0u64;
                        Ok(each_file(&files, |f| f, &cancel, |f| {
                            n += 1;
                            set_progress(&p, n - 1, files.len() as u64);
                            let img = captare_image::encode::open(f)?;
                            let th = captare_image::encode::thumbnail(&img, o.width, o.height);
                            let (ext, bytes) = if o.jpeg {
                                let how = captare_image::encode::EncodeOptions { format: captare_core::config::ImageFormat::Jpeg, jpeg_quality: o.quality.clamp(1, 100) as u8, ..Default::default() };
                                ("jpg", captare_image::encode::encode(&th, &how)?)
                            } else {
                                ("png", captare_image::encode::encode_png(&th)?)
                            };
                            let name = format!("{}_thumb.{ext}", named(options::ORIGINAL, f));
                            let to = o.folder.as_ref().map_or_else(|| f.with_file_name(&name), |d| d.join(&name));
                            Ok(captare_core::fsutil::write_unique(&to, &bytes)?)
                        }))
                    },
                    move |v, (done, failed), _| {
                        let n = done.len();
                        let text = if beside { trn!("Created {n} thumbnail next to the original", "Created {n} thumbnails next to the originals", n) } else { trn!("Created {n} thumbnail", "Created {n} thumbnails", n) };
                        v.s.status = batch_status(text, n, &failed);
                    },
                );
            }
            Tool::VideoConverter => {
                use captare_tools::video::ConvertPreset;
                let f = self.s.files[0].clone();
                let (preset, q) = (ConvertPreset::all()[self.s.preset], self.s.video);
                let out = f.with_extension(preset.extension());
                let out = if out == f { f.with_file_name(format!("{}_converted.{}", f.file_stem().unwrap_or_default().to_string_lossy(), preset.extension())) } else { out };
                self.job_with_progress(
                    cx,
                    move |cancel, p| {
                        let (out, file) = captare_core::fsutil::create_unique(&out)?;
                        drop(file);
                        let opts = captare_tools::video::ConvertOptions { preset, quality: q.quality, width: q.width, fps: q.fps, ..Default::default() };
                        let r = captare_tools::video::convert(&f, &out, &opts, &|x| set_progress(&p, (x * 1000.0) as u64, 1000), &cancel);
                        if r.is_err() {
                            let _ = std::fs::remove_file(&out);
                        }
                        r.map(|_| out)
                    },
                    |v, out, cx| {
                        v.s.status = trf!("Saved {path}", path = out.display());
                        reveal(out, cx);
                    },
                );
            }
            Tool::VideoThumbnailer => {
                let f = self.s.files[0].clone();
                let o = self.o.sheet.clone();
                self.job_with_progress(cx, move |cancel, p| video_pictures(&f, &o, &p, &cancel), |v, made, cx| match made {
                    Pictures::Sheet(img) => {
                        v.s.status = trf!("Contact sheet {width} × {height}", width = img.width(), height = img.height());
                        process(img, cx)
                    }
                    Pictures::Files(n, dir) => {
                        v.s.status = trn!("Saved {n} picture to {folder}", "Saved {n} pictures to {folder}", n, folder = dir.display());
                        reveal(dir, cx);
                    }
                });
            }
            Tool::DirectoryIndexer => {
                use captare_tools::indexer::{IndexFormat, IndexOptions};
                let dir = self.s.files[0].clone();
                let format = [IndexFormat::Html, IndexFormat::Text, IndexFormat::Json, IndexFormat::Xml][self.o.index.format.min(3)];
                let o = self.o.index.clone();
                self.job(
                    cx,
                    move |cancel| {
                        Options::keep(|all| all.index = o.clone());
                        let css = o.css.as_ref().filter(|_| format == IndexFormat::Html).map(|p| read_css(p)).transpose()?;
                        let footer = o.footer.then(|| trf!("Made with Captare on {date}", date = chrono::Local::now().format("%Y-%m-%d %H:%M")));
                        let how = IndexOptions {
                            format,
                            max_depth: o.depth,
                            include_hidden: o.hidden,
                            include_files: o.files,
                            show_sizes: o.sizes,
                            full_path: o.full_path,
                            plain: o.plain,
                            compact: o.compact,
                            css,
                            footer,
                            cancel: Some(cancel),
                            ..Default::default()
                        };
                        let s = captare_tools::indexer::index(&dir, &how)?;
                        let out = captare_core::paths::runtime_dir().join("index");
                        captare_core::fsutil::ensure_private_dir(&out)?;
                        let name = format!("{}_index.{}", dir.file_name().unwrap_or_default().to_string_lossy(), format.extension());
                        let p = captare_core::fsutil::write_unique(&out.join(captare_core::fsutil::sanitize_file_name(&name)), s.as_bytes())?;
                        Ok((s, p))
                    },
                    |v, (s, p), _| {
                        v.s.result = p.display().to_string();
                        v.s.status = trf!("Index created ({size})", size = human_size(s.len() as u64));
                    },
                );
            }
            _ => {}
        }
    }

    /// A tool's form, scrolling when the window is small, over its main button.
    fn form(&mut self, form: gpui::Div, run: &'static str, t: &Theme, cx: &mut Context<Self>) -> gpui::AnyElement {
        div()
            .flex()
            .flex_col()
            .gap_3()
            .flex_1()
            .min_h_0()
            .child(crate::ui::scroll::scrolls("form-bar", form.id("form").flex_1().min_h_0().flex().flex_col().gap_3()))
            .child(div().flex().items_center().gap_2().child(button("go", run, ButtonKind::Primary, t).on_click(cx.listener(|v, _, _, cx| v.run_main(cx)))).children(self.job_controls(t, cx)))
            .into_any_element()
    }

    pub(super) fn area(&self, state: &Entity<EditableTextState>, placeholder: &'static str, t: &Theme) -> impl IntoElement + use<> {
        text_area("area")
            .state(state.downgrade())
            .placeholder(placeholder)
            .placeholder_color(t.text_muted)
            .caret_color(hsla(t.accent))
            .w_full()
            .flex_1()
            .whitespace_normal()
            .overflow_scroll()
            .p_3()
            .rounded(px(t.radius))
            .border_1()
            .border_color(t.border)
            .bg(t.surface)
            .text_sm()
            .text_color(t.text)
            .font_family("monospace")
    }

    pub(super) fn line(&self, state: &Entity<EditableTextState>, placeholder: &'static str, t: &Theme) -> impl IntoElement + use<> {
        gpui_ce_elements::editable_text::text_input(gpui::ElementId::Name(format!("line-{}", state.entity_id()).into()))
            .state(state.downgrade())
            .placeholder(placeholder)
            .placeholder_color(t.text_muted)
            .caret_color(hsla(t.accent))
            .w_full()
            .whitespace_nowrap()
            // Long text scrolls inside the field instead of running past it.
            .min_w_0()
            .overflow_x_scroll()
            .px_3()
            .py(px(7.0))
            .rounded(px(t.radius))
            .border_1()
            .border_color(t.border)
            .bg(t.surface)
            .text_sm()
            .text_color(t.text)
    }

    pub(super) fn file_row(&self, label: &'static str, multiple: bool, filters: crate::ui::dialogs::Filter, t: &Theme, cx: &mut Context<Self>) -> gpui::Div {
        // "Choose Folder…" opens a folder picker (labels are title case).
        let dir = label.to_lowercase().contains("folder");
        let summary = match self.s.files.len() {
            0 => tr("Nothing Selected").to_string(),
            1 => self.s.files[0].display().to_string(),
            n => trn!("{n} file selected", "{n} files selected", n),
        };
        div()
            .flex()
            .items_center()
            .gap_3()
            .child(
                icon_text_button(label, if dir { "folder" } else { "file" }, tr(label), ButtonKind::Normal, t)
                    .on_click(cx.listener(move |v, _, _, cx| v.pick_files(multiple, dir, filters, !multiple, cx))),
            )
            .child(div().flex_1().min_w_0().truncate().text_sm().text_color(t.text_muted).child(summary))
            .when(multiple && !self.s.files.is_empty(), |d| {
                d.child(icon_button("trash", tr("Clear"), t).on_click(cx.listener(|v, _, _, cx| {
                    v.s.files.clear();
                    cx.notify();
                })))
            })
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn stepper(&self, label: &'static str, value: u32, min: u32, max: u32, set: fn(&mut ToolView, u32), t: &Theme, cx: &mut Context<Self>) -> gpui::Div {
        // Steps of 10 above 20, of 1 below.
        let control = stepper(label, value.to_string(), 56.0, false, t, cx, move |v: &mut ToolView, dir, _, cx| {
            set(v, if dir < 0 { value.saturating_sub(if value > 20 { 10 } else { 1 }).max(min) } else { (value + if value >= 20 { 10 } else { 1 }).min(max) });
            cx.notify();
        });
        row(tr(label), None, control, t)
    }

    /// While a job runs: its progress bar (once known) and a Cancel button.
    fn job_controls(&self, t: &Theme, cx: &mut Context<Self>) -> Option<gpui::AnyElement> {
        if !self.s.busy {
            return None;
        }
        let bar = self.s.progress.map(|f| {
            let f = f.clamp(0.0, 1.0);
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(div().w(px(160.0)).h(px(6.0)).rounded_full().bg(t.surface).border_1().border_color(t.border).child(div().h_full().w(px(160.0 * f)).rounded_full().bg(t.accent)))
                .child(div().text_xs().text_color(t.text_muted).child(format!("{:.0}%", f * 100.0)))
        });
        Some(
            div()
                .flex()
                .items_center()
                .gap_2()
                .children(bar)
                .child(button("cancel", tr("Cancel"), ButtonKind::Danger, t).on_click(cx.listener(|v, _, _, _| v.s.cancel.store(true, Ordering::Relaxed))))
                .into_any_element(),
        )
    }

    /// [`ToolView::job`] whose work also reports progress (see [`set_progress`]), shown while it runs.
    fn job_with_progress<T: Send + 'static>(
        &mut self,
        cx: &mut Context<Self>,
        work: impl FnOnce(Arc<AtomicBool>, Progress) -> anyhow::Result<T> + Send + 'static,
        done: impl FnOnce(&mut ToolView, T, &mut Context<Self>) + 'static,
    ) {
        if self.s.busy {
            return;
        }
        let progress: Progress = Arc::new(std::sync::atomic::AtomicU32::new(u32::MAX));
        let shared = progress.clone();
        self.job(cx, move |cancel| work(cancel, shared), done);
        let own = self.s.cancel.clone();
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(std::time::Duration::from_millis(150)).await;
                let running = this
                    .update(cx, |v, cx| {
                        if !v.s.busy || !Arc::ptr_eq(&v.s.cancel, &own) {
                            return false;
                        }
                        let f = progress_fraction(&progress);
                        if f != v.s.progress {
                            v.s.progress = f;
                            cx.notify();
                        }
                        true
                    })
                    .unwrap_or(false);
                if !running {
                    break;
                }
            }
        })
        .detach();
    }

    pub(super) fn shorten(&mut self, url: String, cx: &mut Context<Self>) {
        // A second click while the first link is shortened would shorten it twice.
        if self.s.busy {
            return;
        }
        self.s.busy = true;
        self.s.status = tr("Shortening…").into();
        let task = AppState::config(cx).task_for(self.workflow.as_deref());
        cx.spawn(async move |this, cx| {
            let r = pipeline::shorten(url.clone(), &task, cx).await;
            if let Ok(short) = &r {
                pipeline::record_short_link(&url, short, &task, cx).await;
            }
            let _ = this.update(cx, |v, cx| {
                v.s.busy = false;
                match r {
                    Ok(s) => {
                        let s = s.url;
                        v.s.status.clear();
                        v.s.result = s.clone();
                        cx.background_spawn(async move { crate::trail::failed("cannot copy the text", captare_capture::clipboard::set_text(s)) }).detach();
                    }
                    Err(e) => {
                        crate::trail::error("cannot shorten the link", &e);
                        v.s.status = trf!("Failed: {error}", error = format!("{e:#}"))
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn download_upload(&mut self, url: String, cx: &mut Context<Self>) {
        let settings = AppState::config(cx).upload.clone();
        self.job(
            cx,
            move |cancel| download(&url, &settings, &cancel),
            |v, path, cx| {
                // Cancelled just as it ended. (The upload has its own notifications.)
                if v.s.cancel.load(Ordering::Relaxed) {
                    return;
                }
                pipeline::upload_files(vec![path], v.workflow.clone(), cx);
            },
        );
    }

    pub(super) fn decode_qr_file(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let r = cx
                .background_spawn(async {
                    let f = crate::ui::dialogs::open_file_dialog(tr("Decode QR Code"), false, false, IMAGE_FILTER)?;
                    let Some(f) = f.into_iter().next() else {
                        return Ok(None);
                    };
                    let img = captare_image::encode::open(&f)?;
                    anyhow::Ok(Some(captare_tools::qr::decode(&img)))
                })
                .await;
            let _ = this.update(cx, |v, cx| {
                match r {
                    Ok(Some(codes)) if !codes.is_empty() => {
                        let joined = codes.join("\n");
                        v.text.update(cx, |t, cx| t.emplace(&joined, cx));
                        v.s.status = trn!("Decoded {n} code", "Decoded {n} codes", codes.len());
                    }
                    Ok(Some(_)) => v.s.status = tr("No QR code found").into(),
                    Ok(None) => {}
                    Err(e) => {
                        crate::trail::error("cannot decode the QR code", &e);
                        v.s.status = format!("{e:#}")
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }
}

/// A job's progress in thousandths; `u32::MAX` while still unknown.
type Progress = Arc<std::sync::atomic::AtomicU32>;

/// Record `done` of `total` (nothing while the total is unknown).
fn set_progress(p: &Progress, done: u64, total: u64) {
    if let Some(k) = (done.min(total) * 1000).checked_div(total) {
        p.store(k as u32, Ordering::Relaxed);
    }
}

/// The fraction done (0.0-1.0), once known.
fn progress_fraction(p: &Progress) -> Option<f32> {
    match p.load(Ordering::Relaxed) {
        u32::MAX => None,
        n => Some(n.min(1000) as f32 / 1000.0),
    }
}

/// Create `base`, or `base (2)`, `base (3)`… when taken, and return the folder made.
fn create_unique_dir(base: &Path) -> anyhow::Result<PathBuf> {
    let name = base.file_name().unwrap_or_default().to_string_lossy().into_owned();
    for i in 1..10_000u32 {
        let dir = if i == 1 { base.to_path_buf() } else { base.with_file_name(format!("{name} ({i})")) };
        if let Some(parent) = dir.parent() {
            captare_core::fsutil::ensure_dir(parent, 0o755)?;
        }
        match std::fs::create_dir(&dir) {
            Ok(()) => return Ok(dir),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(anyhow::Error::new(e).context(format!("cannot create {}", dir.display()))),
        }
    }
    anyhow::bail!("could not find a free folder name for {}", base.display())
}

enum Pictures {
    Sheet(RgbaImage),
    Files(usize, PathBuf),
}

/// Pictures of a video: on one sheet, or as files in a new folder beside it.
fn video_pictures(video: &Path, o: &options::Sheet, p: &Progress, cancel: &AtomicBool) -> anyhow::Result<Pictures> {
    use captare_tools::video::{SheetLook, ThumbnailOptions, contact_sheet, extract_frames_with, format_timestamp, probe};
    Options::keep(|all| all.sheet = o.clone());
    let what = ThumbnailOptions { count: o.count, width: o.width, random: o.random };
    let mut frames = extract_frames_with(video, &what, &|x| set_progress(p, (x * 1000.0) as u64, 1000), cancel)?;
    if o.times {
        for (secs, img) in &mut frames {
            stamp_time(img, *secs);
        }
    }
    if o.separate {
        let own = named(options::ORIGINAL, video);
        let dir = create_unique_dir(&video.with_file_name(format!("{own}_pictures")))?;
        for (secs, img) in &frames {
            let name = format!("{own}_{}.png", format_timestamp(*secs).replace(':', "-"));
            captare_core::fsutil::write_unique(&dir.join(name), &captare_image::encode::encode_png(img)?)?;
        }
        return Ok(Pictures::Files(frames.len(), dir));
    }
    let header = if o.info {
        let v = probe(video)?;
        let size = std::fs::metadata(video).map(|m| m.len()).unwrap_or(0);
        let text = format!(
            "{}\n{} · {}\n{} × {} · {} fps · {}",
            video.file_name().unwrap_or_default().to_string_lossy(),
            human_size(size),
            format_timestamp(v.duration_secs),
            v.width,
            v.height,
            (v.fps * 100.0).round() / 100.0,
            v.codec
        );
        text_strip(&text)
    } else {
        None
    };
    let look = SheetLook { columns: o.columns, padding: o.padding, spacing: o.spacing, background: SHEET_COLOR, header, shadow: o.shadow, border: o.border };
    Ok(Pictures::Sheet(contact_sheet(&frames, &look)?))
}

const SHEET_COLOR: [u8; 4] = [24, 24, 27, 255];

/// White text on the sheet's color; none without any font.
fn text_strip(text: &str) -> Option<RgbaImage> {
    let (w, h) = captare_image::text::measure(text, 15.0, "sans-serif", false);
    if w <= 0.0 || h <= 0.0 {
        return None;
    }
    let mut pm = captare_image::to_pixmap(&RgbaImage::from_pixel((w.ceil() as u32).clamp(1, 16_384), h.ceil() as u32, image::Rgba(SHEET_COLOR)))?;
    captare_image::text::draw_text(&mut pm, text, 0.0, 0.0, 15.0, captare_image::Rgba([235, 235, 235, 255]), "sans-serif", false, false);
    Some(captare_image::from_pixmap(&pm))
}

/// A style sheet for the index, which goes into the page.
fn read_css(p: &Path) -> anyhow::Result<String> {
    captare_tools::proc::require_file(p)?;
    anyhow::ensure!(std::fs::metadata(p)?.len() <= 1 << 20, tr("The style sheet is too large"));
    Ok(String::from_utf8_lossy(&std::fs::read(p)?).into_owned())
}

/// Draw the frame's time (`M:SS`) in its bottom-right corner on a dark backdrop.
fn stamp_time(img: &mut RgbaImage, secs: f64) {
    let label = captare_tools::video::format_timestamp(secs);
    let size = (img.height() as f32 * 0.09).clamp(11.0, 28.0);
    let (tw, th) = captare_image::text::measure(&label, size, "sans-serif", true);
    if tw <= 0.0 || th <= 0.0 {
        return; // no fonts on this system
    }
    let pad = (size * 0.3).round();
    let (bw, bh) = ((tw + 2.0 * pad).ceil() as u32, (th + pad).ceil() as u32);
    let margin = (size * 0.35).round() as u32;
    if bw + margin >= img.width() || bh + margin >= img.height() {
        return;
    }
    let (bx, by) = (img.width() - bw - margin, img.height() - bh - margin);
    for y in by..by + bh {
        for x in bx..bx + bw {
            let p = img.get_pixel_mut(x, y);
            for c in &mut p.0[..3] {
                *c = (*c as u32 * 45 / 100) as u8;
            }
        }
    }
    let Some(mut pm) = captare_image::to_pixmap(img) else { return };
    captare_image::text::draw_text(&mut pm, &label, bx as f32 + pad, by as f32 + pad / 2.0, size, captare_image::Rgba([255, 255, 255, 255]), "sans-serif", true, false);
    *img = captare_image::from_pixmap(&pm);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn progress_is_unknown_until_set() {
        let p: Progress = Arc::new(std::sync::atomic::AtomicU32::new(u32::MAX));
        assert_eq!(progress_fraction(&p), None);
        set_progress(&p, 5, 0);
        assert_eq!(progress_fraction(&p), None);
        set_progress(&p, 1, 4);
        assert_eq!(progress_fraction(&p), Some(0.25));
        set_progress(&p, 9, 4);
        assert_eq!(progress_fraction(&p), Some(1.0));
    }

    #[test]
    fn each_split_gets_its_own_folder() {
        let d = tempfile::tempdir().unwrap();
        let base = d.path().join("shot_tiles");
        let a = create_unique_dir(&base).unwrap();
        std::fs::write(a.join("shot_001.png"), b"x").unwrap();
        let b = create_unique_dir(&base).unwrap();
        assert_eq!(a, base);
        assert_eq!(b, d.path().join("shot_tiles (2)"));
        assert!(b.is_dir() && std::fs::read_dir(&b).unwrap().next().is_none());
    }

    #[test]
    fn the_sheets_header_is_readable() {
        let Some(strip) = text_strip("clip.mp4\n1 MB") else { return };
        assert!(strip.height() > 20 && strip.pixels().any(|p| p.0[0] > 200));
    }

    #[test]
    fn timestamps_are_drawn() {
        if captare_image::text::measure("0", 12.0, "sans-serif", true).0 == 0.0 {
            eprintln!("no system fonts available; skipping");
            return;
        }
        let mut img = RgbaImage::from_pixel(320, 180, image::Rgba([0, 120, 200, 255]));
        stamp_time(&mut img, 65.0);
        let changed = img.pixels().filter(|p| p.0 != [0, 120, 200, 255]).count();
        assert!(changed > 100, "{changed}");
        assert_eq!(img.get_pixel(5, 5).0, [0, 120, 200, 255], "only the corner is touched");
        assert!(img.pixels().any(|p| p.0[0] > 200 && p.0[1] > 200 && p.0[2] > 200), "white text");
        // Too small for a label: left alone.
        let mut tiny = RgbaImage::from_pixel(8, 8, image::Rgba([1, 2, 3, 255]));
        stamp_time(&mut tiny, 1.0);
        assert!(tiny.pixels().all(|p| p.0 == [1, 2, 3, 255]));
    }
}
