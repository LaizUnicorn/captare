//! File picking, previews and the background jobs of the extra tools.

use super::*;

impl ExtraView {
    pub(super) fn pick(&mut self, slot: Pick, cx: &mut Context<Self>) {
        let (title, multiple, directory, filters): (&'static str, bool, bool, crate::ui::dialogs::Filter) = match slot {
            Pick::Inputs => (tr("Choose Images"), true, false, IMAGE_FILTER),
            Pick::Single => (tr("Choose an image"), false, false, IMAGE_FILTER),
            Pick::Video => (tr("Choose a Video"), false, false, VIDEO_FILTER),
            Pick::OutDir => (tr("Choose Output Folder"), false, true, &[]),
            Pick::WatermarkImage => (tr("Choose Watermark Image"), false, false, IMAGE_FILTER),
            Pick::Compare(_) => (tr("Choose Image"), false, false, IMAGE_FILTER),
        };
        cx.spawn(async move |this, cx| {
            let r = cx.background_spawn(async move { crate::ui::dialogs::open_file_dialog(title, multiple, directory, filters) }).await;
            let _ = this.update(cx, |v, cx| {
                match r {
                    Ok(files) if !files.is_empty() => v.picked(slot, files, cx),
                    Ok(_) => {}
                    Err(e) => {
                        crate::trail::error("file dialog failed", &e);
                        v.status = format!("{e:#}")
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn picked(&mut self, slot: Pick, files: Vec<PathBuf>, cx: &mut Context<Self>) {
        self.status.clear();
        match slot {
            Pick::Inputs => {
                self.files.extend(files);
                self.files.dedup();
                if matches!(self.tool, ExtraTool::ImageWatermark) {
                    self.load_source(cx);
                }
            }
            Pick::Single => {
                self.files = files.into_iter().take(1).collect();
                match self.tool {
                    ExtraTool::ImageMetadata => self.load_metadata(cx),
                    _ => self.load_source(cx),
                }
            }
            Pick::Video => {
                self.files = files.into_iter().take(1).collect();
                self.load_video(cx);
            }
            Pick::OutDir => self.out_dir = files.into_iter().next(),
            Pick::WatermarkImage => {
                self.wm_image = files.into_iter().next();
                self.refresh_preview(cx);
            }
            Pick::Compare(i) => {
                let Some(p) = files.into_iter().next() else {
                    return;
                };
                self.cmp_paths[i] = Some(p.clone());
                cx.spawn(async move |this, cx| {
                    let r = cx.background_spawn(async move { captare_image::encode::open(&p).map(|img| (crate::ui::tools::render_to_fit(&img), img)) }).await;
                    let _ = this.update(cx, |v, cx| {
                        match r {
                            Ok((shown, img)) => {
                                let old = v.cmp_render[i].replace(shown);
                                v.stale.push(old);
                                v.cmp[i] = Some(Arc::new(img));
                                v.compute_diff(cx);
                            }
                            Err(e) => {
                                crate::trail::error("cannot open the image to compare", &e);
                                v.status = format!("{e:#}")
                            }
                        }
                        cx.notify();
                    });
                })
                .detach();
            }
        }
    }

    pub(super) fn load_source(&mut self, cx: &mut Context<Self>) {
        let Some(p) = self.files.first().cloned() else {
            return;
        };
        cx.spawn(async move |this, cx| {
            let r = cx.background_spawn(async move { captare_image::encode::open(&p) }).await;
            let _ = this.update(cx, |v, cx| {
                match r {
                    Ok(img) => {
                        v.source = Some(Arc::new(img));
                        v.refresh_preview(cx);
                    }
                    Err(e) => {
                        crate::trail::error("cannot open the image", &e);
                        v.status = format!("{e:#}")
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn refresh_preview(&mut self, cx: &mut Context<Self>) {
        let Some(src) = self.source.clone() else {
            return;
        };
        self.preview_gen += 1;
        let generation = self.preview_gen;
        let effects = match self.tool {
            ExtraTool::ImageBeautifier => self.beautify_effects(),
            ExtraTool::ImageWatermark => self.watermark_effects(),
            ExtraTool::IconConverter => Vec::new(),
            _ => return,
        };
        let max = if self.tool == ExtraTool::IconConverter { (256, 256) } else { (1200, 900) };
        let full = self.tool == ExtraTool::ImageBeautifier;
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(120)).await;
            if this.update(cx, |v, _| v.preview_gen != generation).unwrap_or(true) {
                return;
            }
            let (render, result) = cx
                .background_spawn(async move {
                    // Watermark previews at reduced size; the beautifier keeps the full
                    // image because Save/Copy/Upload use the rendered result.
                    let base = if full { (*src).clone() } else { captare_image::encode::thumbnail(&src, max.0, max.1) };
                    let out = captare_image::effects::apply(base, &effects);
                    let shown = captare_image::encode::thumbnail(&out, 1600, 1200);
                    (crate::images::into_render(shown), Arc::new(out))
                })
                .await;
            let _ = this.update(cx, |v, cx| {
                if v.preview_gen == generation {
                    let old = v.preview.replace(render);
                    v.stale.push(old);
                    v.result = Some(result);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub(super) fn beautify_effects(&self) -> Vec<ImageEffect> {
        let (_, from, to) = BG_PRESETS[self.bt_preset.min(BG_PRESETS.len() - 1)];
        let mut fx = Vec::new();
        if self.bt_radius > 0 {
            fx.push(ImageEffect::RoundedCorners { radius: self.bt_radius });
        }
        if self.bt_shadow {
            fx.push(ImageEffect::Shadow { radius: 24.0, offset_x: 0, offset_y: 12, color: CRgba([0, 0, 0, 110]) });
        }
        fx.push(ImageEffect::BackgroundGradient { from: crgba(from, 255), to: crgba(to, 255), angle: 135.0, padding: self.bt_padding, radius: 0 });
        fx
    }

    pub(super) fn watermark_effects(&self) -> Vec<ImageEffect> {
        let alpha = (self.wm_opacity.min(100) as f32 / 100.0 * 255.0).round() as u8;
        if self.wm_use_image {
            match &self.wm_image {
                Some(p) => vec![ImageEffect::WatermarkImage {
                    path: p.to_string_lossy().into_owned(),
                    anchor: self.wm_anchor,
                    margin: self.wm_margin,
                    opacity: self.wm_opacity.min(100) as f32 / 100.0,
                }],
                None => vec![],
            }
        } else {
            vec![ImageEffect::Watermark {
                text: self.wm_text.clone(),
                color: crgba(WM_COLORS[self.wm_color.min(WM_COLORS.len() - 1)].0, alpha),
                size: self.wm_size as f32,
                anchor: self.wm_anchor,
                margin: self.wm_margin,
            }]
        }
    }

    pub(super) fn compute_diff(&mut self, cx: &mut Context<Self>) {
        let (Some(a), Some(b)) = (self.cmp[0].clone(), self.cmp[1].clone()) else {
            return;
        };
        cx.spawn(async move |this, cx| {
            let (shown, pct) = cx
                .background_spawn(async move {
                    let (img, pct) = difference(&a, &b);
                    (crate::ui::tools::render_to_fit(&img), pct)
                })
                .await;
            let _ = this.update(cx, |v, cx| {
                let old = v.diff.replace(shown);
                v.stale.push(old);
                v.diff_pct = Some(pct);
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn load_metadata(&mut self, cx: &mut Context<Self>) {
        let Some(p) = self.files.first().cloned() else {
            return;
        };
        cx.spawn(async move |this, cx| {
            let r = cx.background_spawn(async move { read_metadata(&p) }).await;
            let _ = this.update(cx, |v, cx| {
                match r {
                    Ok(m) => {
                        v.meta = m;
                        if crate::debug_hooks::flag(crate::debug_hooks::RUN) {
                            v.strip_single(cx);
                        }
                    }
                    Err(e) => {
                        crate::trail::error("cannot read the metadata", &e);
                        v.status = format!("{e:#}")
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn load_video(&mut self, cx: &mut Context<Self>) {
        let Some(p) = self.files.first().cloned() else {
            return;
        };
        self.status = tr("Reading video…").into();
        cx.spawn(async move |this, cx| {
            let r = cx.background_spawn(async move { captare_tools::video::probe(&p) }).await;
            let _ = this.update(cx, |v, cx| {
                match r {
                    Ok(info) => {
                        v.t_start = 0.0;
                        v.t_end = info.duration_secs.max(0.0);
                        v.video = Some(info);
                        v.status.clear();
                        v.refresh_frames(cx);
                        if crate::debug_hooks::flag(crate::debug_hooks::RUN) {
                            v.t_start = 1.0;
                            v.t_end = (v.t_end - 1.0).max(1.5);
                            v.trim(cx);
                        }
                    }
                    Err(e) => {
                        crate::trail::error("cannot read the video", &e);
                        v.status = format!("{e:#}")
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn refresh_frames(&mut self, cx: &mut Context<Self>) {
        let Some(p) = self.files.first().cloned() else {
            return;
        };
        self.frame_gen += 1;
        let generation = self.frame_gen;
        // Seeking right to the end yields no frame; stay a little before it.
        let (s, e) = (self.t_start, (self.t_end - 0.3).max(self.t_start));
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(200)).await;
            if this.update(cx, |v, _| v.frame_gen != generation).unwrap_or(true) {
                return;
            }
            let frame = |p: &Path, at: f64| frame_at(p, at, 480).inspect_err(|e| log::debug!("no video frame at {at:.2} s: {e:#}")).ok();
            let frames = cx.background_spawn(async move { [frame(&p, s), frame(&p, e)] }).await;
            let _ = this.update(cx, |v, cx| {
                if v.frame_gen == generation {
                    let [a, b] = frames;
                    let old = std::mem::replace(&mut v.frames, [a.map(crate::images::into_render), b.map(crate::images::into_render)]);
                    old.into_iter().for_each(|o| v.stale.push(o));
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub(super) fn job<T: Send + 'static>(
        &mut self,
        cx: &mut Context<Self>,
        work: impl FnOnce(Arc<AtomicBool>, Arc<AtomicU32>) -> anyhow::Result<T> + Send + 'static,
        done: impl FnOnce(&mut ExtraView, T, &mut Context<Self>) + 'static,
    ) {
        if self.busy {
            return;
        }
        self.busy = true;
        self.status = tr("Working…").into();
        let cancel = Arc::new(AtomicBool::new(false));
        self.cancel = cancel.clone();
        let count = Arc::new(AtomicU32::new(0));
        self.done_count = count.clone();
        cx.notify();
        // Repaint while working so the progress counter moves.
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_millis(300)).await;
                match this.update(cx, |v, cx| {
                    cx.notify();
                    v.busy
                }) {
                    Ok(true) => continue,
                    _ => break,
                }
            }
        })
        .detach();
        cx.spawn(async move |this, cx| {
            let at = std::time::Instant::now();
            let r = cx.background_spawn(async move { work(cancel, count) }).await;
            log::debug!("tool job {} after {} ms", if r.is_ok() { "done" } else { "failed" }, crate::trail::ms(at));
            let _ = this.update(cx, |v, cx| {
                v.busy = false;
                match r {
                    Ok(t) => {
                        v.status.clear();
                        done(v, t, cx)
                    }
                    Err(e) => {
                        crate::trail::error("tool failed", &e);
                        v.status = trf!("Failed: {error}", error = format!("{e:#}"))
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn output_path_for(&self, input: &Path, suffix: &str, ext: &str) -> anyhow::Result<PathBuf> {
        let dir = self.out_dir.clone().or_else(|| input.parent().map(Path::to_path_buf)).unwrap_or_else(|| PathBuf::from("."));
        let stem = input.file_stem().unwrap_or_default().to_string_lossy();
        let name = fsutil::sanitize_file_name(&format!("{stem}{suffix}.{ext}"));
        Ok(dir.join(name))
    }

    pub(super) fn run_batch(&mut self, cx: &mut Context<Self>) {
        if self.files.is_empty() {
            self.status = tr("Add some images first").into();
            cx.notify();
            return;
        }
        let files = self.files.clone();
        let tool = self.tool;
        let out_dir = self.out_dir.clone();
        let plans: Vec<(PathBuf, PathBuf)> = match files
            .iter()
            .map(|f| {
                let (suffix, ext) = match tool {
                    ExtraTool::ImageResizer => ("_resized", if self.keep_format { ext_of(f) } else { self.conv.ext().to_string() }),
                    ExtraTool::ImageConverter => ("", self.conv.ext().to_string()),
                    ExtraTool::ImageWatermark => ("_watermarked", ext_of(f)),
                    ExtraTool::StripMetadata => ("_clean", ext_of(f)),
                    _ => ("", ext_of(f)),
                };
                Ok((f.clone(), self.output_path_for(f, suffix, &ext)?))
            })
            .collect::<anyhow::Result<Vec<_>>>()
        {
            Ok(p) => p,
            Err(e) => {
                crate::trail::error("tool failed", &e);
                self.status = format!("{e:#}");
                return;
            }
        };
        let resize = (self.resize_mode, self.percent, self.width, self.height, self.keep_aspect, self.only_shrink);
        let quality = self.quality.clamp(1, 100) as u8;
        let conv = self.conv;
        let effects = self.watermark_effects();
        let png_compression = AppState::config(cx).output.png_compression;
        self.job(
            cx,
            move |cancel, count| {
                let batch = crate::ui::tools::each_file(&plans, |(input, _)| input, &cancel, |(input, out)| {
                    // Lossless when the format allows (JPEG/PNG/WebP keep their pixels
                    // and the JPEG orientation); re-encode otherwise.
                    if tool == ExtraTool::StripMetadata
                        && let Some(clean) = strip_lossless(input)?
                    {
                        if let Some(parent) = out.parent() {
                            fsutil::ensure_dir(parent, 0o755)?;
                        }
                        let file = fsutil::write_unique(out, &clean)?;
                        count.fetch_add(1, Ordering::Relaxed);
                        return Ok(file);
                    }
                    let img = captare_image::encode::open(input)?;
                    let img = match tool {
                        ExtraTool::ImageResizer => resize_image(&img, resize),
                        ExtraTool::ImageWatermark => captare_image::effects::apply(img, &effects),
                        _ => img,
                    };
                    let bytes = match (tool, conv) {
                        (ExtraTool::ImageConverter, ConvFormat::Ico) => encode_ico(&img, &[16, 32, 48, 256])?,
                        (ExtraTool::ImageConverter, ConvFormat::Img(f)) => encode_as(&img, f, quality, png_compression)?,
                        (ExtraTool::ImageResizer, ConvFormat::Img(f)) if out.extension().and_then(|e| e.to_str()) == Some(f.extension()) => {
                            encode_as(&img, f, quality, png_compression)?
                        }
                        _ => encode_as(&img, format_for_path(out), quality, png_compression)?,
                    };
                    if let Some(parent) = out.parent() {
                        fsutil::ensure_dir(parent, 0o755)?;
                    }
                    let file = fsutil::write_unique(out, &bytes)?;
                    count.fetch_add(1, Ordering::Relaxed);
                    Ok(file)
                });
                Ok(batch)
            },
            move |v, (written, failed), cx| {
                let done = match &out_dir {
                    Some(d) => trn!("Wrote {n} file to {folder}", "Wrote {n} files to {folder}", written.len(), folder = d.display()),
                    None => trn!("Wrote {n} file", "Wrote {n} files", written.len()),
                };
                v.status = crate::ui::tools::batch_status(done, written.len(), &failed);
                if let Some(first) = written.first() {
                    crate::ui::tools::reveal(first.clone(), cx);
                }
            },
        );
    }

    pub(super) fn save_result(&mut self, cx: &mut Context<Self>) {
        let Some(img) = self.result.clone() else {
            return;
        };
        let name = self.files.first().and_then(|p| p.file_stem()).map(|s| format!("{}_beautified.png", s.to_string_lossy())).unwrap_or_else(|| "beautified.png".into());
        self.job(
            cx,
            move |_, _| {
                let Some(path) = crate::ui::dialogs::save_file_dialog(tr("Save Image"), &name, crate::ui::dialogs::PNG_FILTER)? else {
                    return Ok(None);
                };
                let png = captare_image::encode::encode_png(&img)?;
                fsutil::atomic_write(&path, &png, 0o644)?;
                Ok(Some(path))
            },
            |v, p, _| {
                if let Some(p) = p {
                    v.status = trf!("Saved {path}", path = p.display());
                }
            },
        );
    }

    pub(super) fn copy_result(&mut self, cx: &mut Context<Self>) {
        let Some(img) = self.result.clone() else {
            return;
        };
        self.job(
            cx,
            move |_, _| {
                let png = captare_image::encode::encode_png(&img)?;
                captare_capture::clipboard::set_image_png(png)
            },
            |v, _, _| v.status = tr("Copied to clipboard").into(),
        );
    }

    pub(super) fn upload_result(&mut self, cx: &mut Context<Self>) {
        let Some(img) = self.result.clone() else {
            return;
        };
        self.status = tr("Uploading…").into();
        crate::pipeline::upload_image((*img).clone(), cx);
    }

    pub(super) fn make_icon(&mut self, cx: &mut Context<Self>) {
        let Some(src) = self.source.clone() else {
            self.status = tr("Choose an image first").into();
            return;
        };
        let mut sizes = self.ico_sizes.clone();
        sizes.sort_unstable();
        if sizes.is_empty() {
            self.status = tr("Select at least one size").into();
            return;
        }
        let name = self.files.first().and_then(|p| p.file_stem()).map(|s| format!("{}.ico", s.to_string_lossy())).unwrap_or_else(|| "icon.ico".into());
        self.job(
            cx,
            move |_, _| {
                let bytes = encode_ico(&src, &sizes)?;
                let Some(path) = crate::ui::dialogs::save_file_dialog(tr("Save Icon"), &name, &[(tr("Icon"), &["ico"])])? else {
                    return Ok(None);
                };
                fsutil::atomic_write(&path, &bytes, 0o644)?;
                Ok(Some(path))
            },
            |v, p, _| {
                if let Some(p) = p {
                    v.status = trf!("Saved {path}", path = p.display());
                }
            },
        );
    }

    pub(super) fn strip_single(&mut self, cx: &mut Context<Self>) {
        let Some(input) = self.files.first().cloned() else {
            return;
        };
        let out = match self.output_path_for(&input, "_clean", &ext_of(&input)) {
            Ok(o) => o,
            Err(e) => {
                crate::trail::error("cannot name the copy without metadata", &e);
                self.status = format!("{e:#}");
                return;
            }
        };
        let png_compression = AppState::config(cx).output.png_compression;
        self.job(
            cx,
            move |_, _| {
                if let Some(clean) = strip_lossless(&input)? {
                    return Ok(fsutil::write_unique(&out, &clean)?);
                }
                let img = captare_image::encode::open(&input)?;
                let bytes = encode_as(&img, format_for_path(&out), 95, png_compression)?;
                Ok(fsutil::write_unique(&out, &bytes)?)
            },
            |v, p, _| v.status = trf!("Saved a clean copy: {path}", path = p.display()),
        );
    }

    pub(super) fn make_gif(&mut self, cx: &mut Context<Self>) {
        if self.files.len() < 2 {
            self.status = tr("Add at least two images").into();
            return;
        }
        let files = self.files.clone();
        let (delay, scale, looping) = (self.gif_delay.clamp(20, 60_000), self.gif_scale.clamp(5, 400), self.gif_loop);
        self.job(
            cx,
            move |cancel, count| {
                let bytes = build_gif(&files, delay, scale, looping, &cancel, &count)?;
                let Some(path) = crate::ui::dialogs::save_file_dialog(tr("Save GIF"), "animation.gif", crate::ui::dialogs::GIF_FILTER)? else {
                    return Ok(None);
                };
                fsutil::atomic_write(&path, &bytes, 0o644)?;
                Ok(Some((path, bytes.len())))
            },
            |v, r, _| {
                if let Some((p, n)) = r {
                    v.status = trf!("Saved {path} ({size})", path = p.display(), size = human_size(n as u64));
                }
            },
        );
    }

    pub(super) fn trim(&mut self, cx: &mut Context<Self>) {
        let (Some(input), Some(info)) = (self.files.first().cloned(), self.video.as_ref()) else {
            return;
        };
        let (start, end) = (self.t_start.max(0.0), self.t_end.min(info.duration_secs.max(0.0)));
        if end - start < 0.1 {
            self.status = tr("The end must be after the start").into();
            return;
        }
        let copy = self.copy_streams;
        self.job(
            cx,
            move |cancel, _| {
                if copy {
                    let out = trim_copy(&input, start, end, &cancel)?;
                    Ok(out)
                } else {
                    use captare_tools::video::{ConvertOptions, ConvertPreset, convert};
                    let preset = match ext_of(&input).as_str() {
                        "webm" => ConvertPreset::WebmVp9,
                        "gif" => ConvertPreset::Gif,
                        _ => ConvertPreset::Mp4H264,
                    };
                    let target = input.with_file_name(format!("{}_trimmed.{}", input.file_stem().unwrap_or_default().to_string_lossy(), preset.extension()));
                    let (out, f) = fsutil::create_unique(&target)?;
                    drop(f);
                    let opts = ConvertOptions { preset, start_secs: Some(start), end_secs: Some(end), ..Default::default() };
                    if let Err(e) = convert(&input, &out, &opts, &|_| {}, &cancel) {
                        let _ = std::fs::remove_file(&out);
                        return Err(e);
                    }
                    Ok(out)
                }
            },
            |v, out, cx| {
                v.status = trf!("Saved {path}", path = out.display());
                crate::ui::tools::reveal(out, cx);
            },
        );
    }
}
