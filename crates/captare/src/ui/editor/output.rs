//! Finishing the edit (ShareX task buttons): done, save, save as, copy, upload, print,
//! pin, plus New / Open image.

use super::*;

impl Editor {
    pub(super) fn output(&self) -> RgbaImage {
        self.doc.render()
    }

    pub(super) fn remember_bounds(&mut self, window: &Window) {
        let b = window.window_bounds();
        self.prefs.last_maximized = matches!(b, gpui::WindowBounds::Maximized(_));
        let r = b.get_bounds();
        self.prefs.last_bounds = Some((f32::from(r.origin.x), f32::from(r.origin.y), f32::from(r.size.width), f32::from(r.size.height)));
    }

    pub(super) fn close(&mut self, result: Option<RgbaImage>, window: &mut Window) {
        self.remember_bounds(window);
        self.save_prefs();
        if let Some(tx) = self.done.take() {
            let _ = tx.send(result);
        }
        window.remove_window();
    }

    /// Esc with nothing selected: cancel the task / close the window.
    pub(super) fn cancel(&mut self, window: &mut Window) {
        self.close(None, window);
    }

    /// ShareX "Auto close editor on task": close after copy/save/upload/print.
    fn after_task(&mut self, window: &mut Window) {
        if self.prefs.auto_close {
            self.close(None, window);
        }
    }

    pub(super) fn action_done(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.finish_text(cx);
        match self.mode.clone() {
            EditorMode::Pipeline => {
                let img = self.output();
                if self.prefs.auto_copy {
                    copy_image(img.clone());
                }
                self.close(Some(img), window);
            }
            EditorMode::File(p) => {
                if self.prefs.auto_copy {
                    copy_image(self.output());
                }
                self.save_to(p, cx);
                self.after_task(window);
            }
            EditorMode::Untitled => self.action_save_as(window, cx),
        }
    }

    pub(super) fn action_save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.mode.clone() {
            EditorMode::File(p) => {
                self.finish_text(cx);
                self.save_to(p, cx);
                self.after_task(window);
            }
            _ => self.action_save_as(window, cx),
        }
    }

    pub(super) fn save_to(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        let img = self.output();
        let config = AppState::config(cx).clone();
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_spawn(async move {
                    let ext = path.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
                    let format = match ext.as_str() {
                        "jpg" | "jpeg" => captare_core::config::ImageFormat::Jpeg,
                        "webp" => captare_core::config::ImageFormat::Webp,
                        "bmp" => captare_core::config::ImageFormat::Bmp,
                        "tif" | "tiff" => captare_core::config::ImageFormat::Tiff,
                        "gif" => captare_core::config::ImageFormat::Gif,
                        _ => captare_core::config::ImageFormat::Png,
                    };
                    let bytes = captare_image::encode::encode(
                        &img,
                        &captare_image::encode::EncodeOptions { format, jpeg_quality: config.output.jpeg_quality, png_compression: config.output.png_compression },
                    )?;
                    captare_core::fsutil::atomic_write(&path, &bytes, 0o644)?;
                    anyhow::Ok(path)
                })
                .await;
            let _ = this.update(cx, |e, cx| match res {
                Ok(p) => {
                    e.dirty = false;
                    if matches!(e.mode, EditorMode::Untitled) {
                        e.mode = EditorMode::File(p.clone());
                    }
                    crate::pipeline::notify(tr("Image saved"), p.display().to_string(), Some(p), vec![], cx);
                }
                Err(err) => crate::pipeline::error(tr("Save failed"), &err, cx),
            });
        })
        .detach();
    }

    pub(super) fn action_save_as(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.finish_text(cx);
        let name = match &self.mode {
            EditorMode::File(p) => p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
            EditorMode::Pipeline | EditorMode::Untitled => "annotated.png".into(),
        };
        let handle = window.window_handle();
        let auto_close = self.prefs.auto_close;
        cx.spawn(async move |this, cx| {
            let chosen = cx
                .background_spawn(async move { crate::ui::dialogs::save_file_dialog(tr("Save Image As"), &name, &[(tr("Images"), &["png", "jpg", "webp", "bmp", "tif", "gif"])]) })
                .await;
            if let Ok(Some(p)) = chosen {
                let _ = handle.update(cx, |_, window, cx| {
                    let _ = this.update(cx, |e, cx| {
                        e.save_to(p, cx);
                        if auto_close {
                            e.close(None, window);
                        }
                    });
                });
            }
        })
        .detach();
    }

    pub(super) fn action_copy(&mut self, cx: &mut Context<Self>) {
        self.finish_text(cx);
        copy_image(self.output());
        crate::pipeline::notify_text(tr("Image copied to clipboard"), "", cx);
    }

    pub(super) fn action_upload(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.finish_text(cx);
        let img = self.output();
        if matches!(self.mode, EditorMode::Pipeline) || self.prefs.auto_close {
            self.close(None, window);
        }
        crate::pipeline::upload_image(img, cx);
    }

    pub(super) fn action_pin(&mut self, cx: &mut Context<Self>) {
        self.finish_text(cx);
        let img = self.output();
        crate::ui::pin::open(img, None, cx);
    }

    /// Print through CUPS (`lp`), like ShareX's "Print image".
    pub(super) fn action_print(&mut self, cx: &mut Context<Self>) {
        self.finish_text(cx);
        let img = self.output();
        cx.spawn(async move |_, cx| {
            let res = cx
                .background_spawn(async move {
                    let dir = std::env::temp_dir().join(format!("captare-print-{}", std::process::id()));
                    std::fs::create_dir_all(&dir)?;
                    let path = dir.join("print.png");
                    std::fs::write(&path, captare_image::encode::encode_png(&img)?)?;
                    crate::ui::task_windows::print_file(&path)
                })
                .await;
            cx.update(|cx| match res {
                Ok(()) => crate::pipeline::notify_text(tr("Sent to the printer"), "", cx),
                Err(e) => crate::pipeline::error(tr("Print failed"), &e, cx),
            });
        })
        .detach();
    }

    /// Open an image file in a new editor window.
    pub(super) fn action_open(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |_, cx| {
            let files = cx.background_spawn(async { crate::ui::dialogs::open_file_dialog(tr("Open Image"), false, false, crate::ui::dialogs::INSERT_IMAGE_FILTER) }).await;
            if let Ok(files) = files
                && let Some(p) = files.into_iter().next()
            {
                cx.update(|cx| open_file(p, cx));
            }
        })
        .detach();
    }

    /// New blank image in a new editor window (ShareX "New image").
    pub(super) fn new_image(&mut self, w: u32, h: u32, color: CRgba, cx: &mut Context<Self>) {
        let img = captare_image::ops::new_image(w, h, color);
        self.save_prefs();
        cx.defer(move |cx| drop(open(img, EditorMode::Untitled, cx)));
    }
}

fn copy_image(img: RgbaImage) {
    std::thread::spawn(move || {
        if let Err(e) = captare_image::encode::encode_png(&img).and_then(captare_capture::clipboard::set_image_png) {
            log::error!("copy failed: {e:#}");
        }
    });
}
