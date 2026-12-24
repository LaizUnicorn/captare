//! File picking, previews and the background jobs of the extra tools.

use super::*;

impl ExtraView {
    pub(super) fn pick(&mut self, slot: Pick, cx: &mut Context<Self>) {
        let (title, multiple, directory, filters): (&'static str, bool, bool, crate::ui::dialogs::Filter) = match slot {
            Pick::Inputs => (tr("Choose Images"), true, false, IMAGE_FILTER),
            Pick::Single => (tr("Choose an image"), false, false, IMAGE_FILTER),
            Pick::Video => (tr("Choose a Video"), false, false, FILM_FILTER),
            Pick::OutDir => (tr("Choose Output Folder"), false, true, &[]),
            Pick::WatermarkImage => (tr("Choose Watermark Image"), false, false, IMAGE_FILTER),
            Pick::Backdrop => (tr("Choose Background Image"), false, false, IMAGE_FILTER),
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
                for f in files {
                    if !self.files.contains(&f) {
                        self.files.push(f);
                    }
                }
                self.files_changed(cx);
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
            Pick::Backdrop => {
                if let Some(p) = files.into_iter().next() {
                    (self.bt.image, self.bt.background) = (Some(p), Backdrop::Image);
                    self.refresh_preview(cx);
                }
            }
            Pick::WatermarkImage => {
                self.wm_image = files.into_iter().next();
                self.refresh_preview(cx);
            }
            Pick::Compare(i) => {
                let Some(p) = files.into_iter().next() else {
                    return;
                };
                let generation = self.clear_compared(i, p.clone());
                cx.spawn(async move |this, cx| {
                    let r = cx.background_spawn(async move { captare_image::encode::open(&p).map(|img| (crate::ui::tools::render_to_fit(&img), img)) }).await;
                    let _ = this.update(cx, |v, cx| {
                        if v.cmp_gen[i] != generation {
                            return;
                        }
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

    /// Let go of everything made from the files chosen before. Returns the new load's number.
    pub(super) fn clear_loaded(&mut self) -> u64 {
        (self.source, self.source_path, self.result, self.video) = (None, None, None, None);
        self.meta.clear();
        (self.t_start, self.t_end) = (0.0, 0.0);
        self.stale.push(self.preview.take());
        for old in std::mem::take(&mut self.frames) {
            self.stale.push(old);
        }
        self.preview_gen += 1;
        self.frame_gen += 1;
        self.load_gen += 1;
        self.load_gen
    }

    /// The same for one of the two compared images, which `p` takes the place of.
    pub(super) fn clear_compared(&mut self, i: usize, p: PathBuf) -> u64 {
        self.cmp_paths[i] = Some(p);
        self.cmp[i] = None;
        self.stale.push(self.cmp_render[i].take());
        self.stale.push(self.diff.take());
        self.diff_pct = None;
        self.preview_gen += 1;
        self.cmp_gen[i] += 1;
        self.cmp_gen[i]
    }

    /// The file list changed: the watermark preview shows its first file.
    pub(super) fn files_changed(&mut self, cx: &mut Context<Self>) {
        if self.tool == ExtraTool::ImageWatermark && self.files.first() != self.source_path.as_ref() {
            self.load_source(cx);
        }
    }

    pub(super) fn load_source(&mut self, cx: &mut Context<Self>) {
        let generation = self.clear_loaded();
        let Some(p) = self.files.first().cloned() else {
            return;
        };
        self.source_path = Some(p.clone());
        cx.spawn(async move |this, cx| {
            let r = cx.background_spawn(async move { captare_image::encode::open(&p) }).await;
            let _ = this.update(cx, |v, cx| {
                if v.load_gen != generation {
                    return;
                }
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
        // Made with the settings before.
        self.result = None;
        let generation = self.preview_gen;
        let effects = match self.tool {
            ExtraTool::ImageBeautifier => self.beautify_effects(),
            ExtraTool::ImageWatermark => self.watermark_effects(),
            ExtraTool::IconConverter => Vec::new(),
            _ => return,
        };
        let icon = self.tool == ExtraTool::IconConverter;
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(120)).await;
            if this.update(cx, |v, _| v.preview_gen != generation).unwrap_or(true) {
                return;
            }
            let (render, result) = cx
                .background_spawn(async move {
                    // The effects' sizes are pixels of the full image, so it is shown
                    // smaller only afterwards.
                    let base = if icon { captare_image::encode::thumbnail(&src, 256, 256) } else { (*src).clone() };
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
        let edge = self.source.as_ref().and_then(|s| s.get_pixel_checked(0, 0)).map_or(CRgba::TRANSPARENT, |p| CRgba(p.0));
        self.bt.effects(edge)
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
        self.preview_gen += 1;
        let generation = self.preview_gen;
        cx.spawn(async move |this, cx| {
            let (shown, pct) = cx
                .background_spawn(async move {
                    let (img, pct) = difference(&a, &b);
                    (crate::ui::tools::render_to_fit(&img), pct)
                })
                .await;
            let _ = this.update(cx, |v, cx| {
                if v.preview_gen != generation {
                    return;
                }
                let old = v.diff.replace(shown);
                v.stale.push(old);
                v.diff_pct = Some(pct);
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn load_metadata(&mut self, cx: &mut Context<Self>) {
        let generation = self.clear_loaded();
        let Some(p) = self.files.first().cloned() else {
            return;
        };
        cx.spawn(async move |this, cx| {
            let r = cx.background_spawn(async move { read_metadata(&p) }).await;
            let _ = this.update(cx, |v, cx| {
                if v.load_gen != generation {
                    return;
                }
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
        let generation = self.clear_loaded();
        let Some(p) = self.files.first().cloned() else {
            return;
        };
        self.status = tr("Reading video…").into();
        cx.spawn(async move |this, cx| {
            let r = cx.background_spawn(async move { captare_tools::video::probe(&p) }).await;
            let _ = this.update(cx, |v, cx| {
                if v.load_gen != generation {
                    return;
                }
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
            let own = cancel.clone();
            let r = cx.background_spawn(async move { work(cancel, count) }).await;
            log::debug!("tool job {} after {} ms", if r.is_ok() { "done" } else { "failed" }, crate::trail::ms(at));
            let _ = this.update(cx, |v, cx| {
                v.busy = false;
                match r {
                    Ok(t) => {
                        v.status.clear();
                        done(v, t, cx);
                        // A batch stopped with Cancel ends with what it did so far: say
                        // that it was cancelled, not only "Wrote 3 files".
                        if own.load(Ordering::Relaxed) {
                            v.status = crate::ui::tools::cancelled_status(&v.status);
                        }
                    }
                    // Stopped with Cancel: not a failure.
                    Err(_) if own.load(Ordering::Relaxed) => {
                        log::info!("tool job cancelled");
                        v.status = tr("Cancelled").into();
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
        let tool = self.tool;
        let mark = (tool == ExtraTool::ImageWatermark && self.wm_use_image).then(|| self.wm_image.clone());
        if mark == Some(None) {
            self.status = tr("Choose a watermark image first").into();
            cx.notify();
            return;
        }
        let files = self.files.clone();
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
                if tool == ExtraTool::ImageConverter {
                    let folder = self.out_dir.clone().or_else(|| f.parent().map(Path::to_path_buf)).unwrap_or_else(|| PathBuf::from("."));
                    return Ok((f.clone(), folder.join(fsutil::sanitize_file_name(&format!("{}.{ext}", named(&self.o.convert.name, f))))));
                }
                Ok((f.clone(), self.output_path_for(f, suffix, &ext)?))
            })
            .collect::<anyhow::Result<Vec<_>>>()
        {
            Ok(p) => p,
            Err(e) => {
                crate::trail::error("tool failed", &e);
                self.status = format!("{e:#}");
                cx.notify();
                return;
            }
        };
        let resize = (self.resize_mode, self.percent, self.width, self.height, self.keep_aspect, self.only_shrink);
        let quality = self.quality.clamp(1, 100) as u8;
        let conv = self.conv;
        let effects = self.watermark_effects();
        let png_compression = AppState::config(cx).output.png_compression;
        let how = self.o.convert.clone();
        self.job(
            cx,
            move |cancel, count| {
                if tool == ExtraTool::ImageConverter {
                    Options::keep(|all| all.convert = how.clone());
                }
                // An unreadable mark would be left out of every picture.
                if let Some(Some(p)) = &mark {
                    captare_image::encode::open(p)?;
                }
                let (mut first_only, mut limited) = (0, 0);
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
                    let (img, too_large) = match tool {
                        ExtraTool::ImageResizer => resize_image(&img, resize),
                        ExtraTool::ImageWatermark => (captare_image::effects::apply(img, &effects), false),
                        _ => (img, false),
                    };
                    let (out, bytes) = match (tool, conv) {
                        (ExtraTool::ImageConverter, ConvFormat::Ico) => (out.clone(), encode_ico(&prepared(img, None, &how), &[16, 32, 48, 256])?),
                        (ExtraTool::ImageConverter, ConvFormat::Img(f)) => (out.clone(), convert_image(img, f, &how)?),
                        _ => {
                            let out = writable_name(out);
                            let bytes = encode_as(&img, format_for_path(&out), quality, png_compression)?;
                            (out, bytes)
                        }
                    };
                    if let Some(parent) = out.parent() {
                        fsutil::ensure_dir(parent, 0o755)?;
                    }
                    let file = fsutil::write_unique(&out, &bytes)?;
                    count.fetch_add(1, Ordering::Relaxed);
                    first_only += loses_pictures(input) as usize;
                    limited += too_large as usize;
                    Ok(file)
                });
                Ok((batch, first_only, limited))
            },
            move |v, ((written, failed), first_only, limited), cx| {
                let done = match &out_dir {
                    Some(d) => trn!("Wrote {n} file to {folder}", "Wrote {n} files to {folder}", written.len(), folder = d.display()),
                    None => trn!("Wrote {n} file", "Wrote {n} files", written.len()),
                };
                v.status = crate::ui::tools::batch_status(done, written.len(), &failed);
                if first_only > 0 {
                    v.status += &format!(" · {}", first_only_note(first_only));
                }
                if limited > 0 {
                    v.status += &format!(" · {}", trn!("{n} picture was made smaller than asked to fit the size limit", "{n} pictures were made smaller than asked to fit the size limit", limited));
                }
                if let Some(first) = written.first() {
                    crate::ui::tools::reveal(first.clone(), cx);
                }
            },
        );
    }

    /// The picture as the settings are now: the preview's when that is ready, else it is
    /// made by calling this.
    pub(super) fn finished(&self) -> Option<Box<dyn FnOnce() -> Arc<RgbaImage> + Send>> {
        if self.tool == ExtraTool::ImageBeautifier && self.source.is_some() {
            let bt = self.bt.clone();
            std::thread::spawn(move || bt.save());
        }
        if let Some(img) = self.result.clone() {
            return Some(Box::new(move || img));
        }
        let (src, effects) = (self.source.clone()?, self.beautify_effects());
        Some(Box::new(move || Arc::new(captare_image::effects::apply((*src).clone(), &effects))))
    }

    pub(super) fn save_result(&mut self, cx: &mut Context<Self>) {
        let Some(img) = self.finished() else {
            return;
        };
        let name = self.files.first().and_then(|p| p.file_stem()).map(|s| format!("{}_beautified.png", s.to_string_lossy())).unwrap_or_else(|| "beautified.png".into());
        self.job(
            cx,
            move |cancel, _| {
                let Some(to) = crate::ui::dialogs::save_file_dialog_as(tr("Save Image"), &name, "PNG", "png")? else {
                    return Ok(None);
                };
                let png = captare_image::encode::encode_png(&img())?;
                write_unless_cancelled(&to, &png, &cancel).map(Some)
            },
            |v, p, _| {
                if let Some(p) = p {
                    v.status = trf!("Saved {path}", path = p.display());
                }
            },
        );
    }

    pub(super) fn copy_result(&mut self, cx: &mut Context<Self>) {
        let Some(img) = self.finished() else {
            return;
        };
        self.job(
            cx,
            move |_, _| {
                let png = captare_image::encode::encode_png(&img())?;
                captare_capture::clipboard::set_image_png(png)
            },
            |v, _, _| v.status = tr("Copied to clipboard").into(),
        );
    }

    pub(super) fn upload_result(&mut self, cx: &mut Context<Self>) {
        if crate::pipeline::uploads_off(cx) {
            return;
        }
        let Some(img) = self.finished() else {
            return;
        };
        self.job(
            cx,
            move |_, _| Ok(img()),
            |v, img, cx| {
                v.status = tr("Uploading…").into();
                crate::pipeline::upload_image(Arc::unwrap_or_clone(img), |_| {}, cx);
            },
        );
    }

    pub(super) fn make_icon(&mut self, cx: &mut Context<Self>) {
        let Some(src) = self.source.clone() else {
            self.status = tr("Choose an image first").into();
            return cx.notify();
        };
        let mut sizes = self.ico_sizes.clone();
        sizes.sort_unstable();
        if sizes.is_empty() {
            self.status = tr("Select at least one size").into();
            return cx.notify();
        }
        let name = self.files.first().and_then(|p| p.file_stem()).map(|s| format!("{}.ico", s.to_string_lossy())).unwrap_or_else(|| "icon.ico".into());
        self.job(
            cx,
            move |cancel, _| {
                let bytes = encode_ico(&src, &sizes)?;
                let Some(to) = crate::ui::dialogs::save_file_dialog_as(tr("Save Icon"), &name, tr("Icon"), "ico")? else {
                    return Ok(None);
                };
                write_unless_cancelled(&to, &bytes, &cancel).map(Some)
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
                return cx.notify();
            }
        };
        let png_compression = AppState::config(cx).output.png_compression;
        self.job(
            cx,
            move |_, _| {
                if let Some(clean) = strip_lossless(&input)? {
                    return Ok((fsutil::write_unique(&out, &clean)?, false));
                }
                let img = captare_image::encode::open(&input)?;
                let out = writable_name(&out);
                let bytes = encode_as(&img, format_for_path(&out), 95, png_compression)?;
                Ok((fsutil::write_unique(&out, &bytes)?, loses_pictures(&input)))
            },
            |v, (p, first_only), _| {
                v.status = trf!("Saved a clean copy: {path}", path = p.display());
                if first_only {
                    v.status += &format!(" · {}", first_only_note(1));
                }
            },
        );
    }

    pub(super) fn make_gif(&mut self, cx: &mut Context<Self>) {
        if self.files.len() < 2 {
            self.status = tr("Add at least two images").into();
            return cx.notify();
        }
        let files = self.files.clone();
        let o = self.o.gif.clone();
        self.job(
            cx,
            move |cancel, count| {
                Options::keep(|all| all.gif = o.clone());
                let bytes = build_gif(&files, &o, &cancel, &count)?;
                let Some(to) = crate::ui::dialogs::save_file_dialog_as(tr("Save GIF"), "animation.gif", "GIF", "gif")? else {
                    return Ok(None);
                };
                let path = write_unless_cancelled(&to, &bytes, &cancel)?;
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
            // None chosen, still being read, or not readable (that reason stays).
            if self.files.is_empty() || self.status.is_empty() {
                self.status = tr("Choose a file first").into();
                cx.notify();
            }
            return;
        };
        let (start, end) = (self.t_start.max(0.0), self.t_end.min(info.duration_secs.max(0.0)));
        if end - start < 0.1 {
            self.status = tr("The end must be after the start").into();
            return cx.notify();
        }
        // Copying the streams only works for what captare-media can cut (MP4, Matroska);
        // AVI, WMV, FLV, GIF... are re-encoded instead of failing every time.
        let copy = self.copy_streams && captare_media::remux::can_copy(&input);
        let converted = self.copy_streams && !copy;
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
            move |v, out, cx| {
                v.status = trf!("Saved {path}", path = out.display());
                if converted {
                    v.status += &format!(" · {}", tr("This type can't be cut without converting it, so it was re-encoded."));
                }
                crate::ui::tools::reveal(out, cx);
            },
        );
    }
}

/// Write what a save dialog was for, unless Cancel was pressed while it was open.
fn write_unless_cancelled(to: &crate::ui::dialogs::SaveTarget, data: &[u8], cancel: &AtomicBool) -> anyhow::Result<PathBuf> {
    if cancel.load(Ordering::Relaxed) {
        anyhow::bail!("cancelled");
    }
    to.write(data)
}
