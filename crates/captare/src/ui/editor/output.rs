//! Finishing the edit (ShareX task buttons): done, save, save as, copy, upload, print,
//! pin, plus New / Open image.

use std::path::Path;

use captare_core::config::ImageFormat;
use captare_image::encode::EncodeOptions;

use super::*;

impl Editor {
    /// Render the finished image in the background (a big image with many shapes takes a
    /// while), then hand it to `then` in this window with the revision it came from.
    fn with_output(&mut self, window: &Window, cx: &mut Context<Self>, then: impl FnOnce(&mut Editor, RgbaImage, u64, &mut Window, &mut Context<Editor>) + 'static) {
        let doc = self.doc.clone();
        let revision = self.revision;
        let handle = window.window_handle();
        cx.spawn(async move |this, cx| {
            let img = cx.background_spawn(async move { doc.render() }).await;
            let _ = handle.update(cx, |_, window, cx| this.update(cx, |e, cx| then(e, img, revision, window, cx)));
        })
        .detach();
    }

    pub(super) fn remember_bounds(&mut self, window: &Window) {
        let b = window.window_bounds();
        self.prefs.last_maximized = matches!(b, gpui::WindowBounds::Maximized(_));
        let r = b.get_bounds();
        self.prefs.last_bounds = Some((f32::from(r.origin.x), f32::from(r.origin.y), f32::from(r.size.width), f32::from(r.size.height)));
    }

    pub(super) fn close(&mut self, result: Edited, window: &mut Window) {
        self.remember_bounds(window);
        self.save_prefs();
        if let Some(tx) = self.done.take() {
            let _ = tx.send(result);
        }
        window.remove_window();
    }

    /// Esc with nothing selected: cancel the task / close the window, the same way as
    /// the close button (asking first when there are unsaved edits).
    pub(super) fn cancel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        window.defer(cx, crate::ui::csd::request_close);
    }

    pub(super) fn action_done(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.apply_crop(cx);
        self.finish_text(cx);
        match self.mode.clone() {
            EditorMode::Pipeline => self.with_output(window, cx, |e, img, revision, window, cx| {
                if e.revision != revision || e.editing_now() {
                    log::info!("editor: Done not applied, image was edited while rendering");
                    crate::pipeline::notify_text(tr("Not finished"), tr("The image was edited while rendering. Click Done again."), cx);
                    return;
                }
                if e.prefs.auto_copy {
                    copy_image(img.clone(), cx, |_| {});
                }
                e.close(Edited::Done(img), window);
            }),
            EditorMode::File(p) => {
                if self.prefs.auto_copy {
                    copy_doc(self.doc.clone(), cx, |_| {});
                }
                self.save_to(p, true, window, cx);
            }
            EditorMode::Untitled => self.action_save_as(window, cx),
        }
    }

    pub(super) fn action_save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.mode.clone() {
            EditorMode::File(p) => {
                self.apply_crop(cx);
                self.finish_text(cx);
                self.save_to(p, true, window, cx);
            }
            _ => self.action_save_as(window, cx),
        }
    }

    /// Save to `path`; `own` when that is the file being edited rather than one just chosen
    /// in a dialog. With ShareX's "Auto close editor on task" the window closes once the
    /// image is safely written.
    pub(super) fn save_to(&mut self, path: PathBuf, own: bool, window: &Window, cx: &mut Context<Self>) {
        use std::sync::atomic::Ordering;
        let doc = self.doc.clone();
        let revision = self.revision;
        let save_gen = self.save_gen.clone();
        let save_id = save_gen.fetch_add(1, Ordering::SeqCst) + 1;
        let close = self.prefs.auto_close.then(|| window.window_handle());
        let output = &AppState::config(cx).output;
        let opts = EncodeOptions { jpeg_quality: output.jpeg_quality, png_compression: output.png_compression, ..Default::default() };
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_spawn(async move {
                    if save_gen.load(Ordering::SeqCst) != save_id {
                        return Ok(None);
                    }
                    let img = doc.render();
                    if save_gen.load(Ordering::SeqCst) != save_id {
                        return Ok(None);
                    }
                    if own {
                        return replace_file(&path, &img, opts).map(Some);
                    }
                    write_as(&path, &img, opts).map(Some)
                })
                .await;
            // Reported even when the window is gone.
            cx.update(|cx| match res {
                Ok(None) => log::debug!("editor: skipped stale save #{save_id}"),
                Ok(Some(p)) => {
                    log::info!("editor: saved {}", p.display());
                    // Saved over a file Captare keeps a hash of: the new contents are what it is now.
                    crate::integrity::rewritten(p.clone(), cx);
                    let all_saved = this.update(cx, |e, _| {
                        // After Save As, Save writes to the file just chosen (a capture's
                        // editor still hands its image back to the task).
                        if e.save_gen.load(Ordering::SeqCst) == save_id && (own || !matches!(e.mode, EditorMode::Pipeline)) {
                            e.mode = EditorMode::File(p.clone());
                        }
                        // Drawn on while it was being written: that part isn't saved.
                        if e.revision == revision {
                            e.dirty = false;
                            e.copied = None;
                        }
                        e.revision == revision && !e.editing_now() && !e.op_busy()
                    });
                    crate::pipeline::notify(tr("Image saved"), p.display().to_string(), Some(p), vec![], cx);
                    if let (Some(w), Ok(true)) = (close, all_saved) {
                        let _ = w.update(cx, |_, window, cx| this.update(cx, |e, _| e.close(Edited::Cancelled, window)));
                    }
                }
                Err(err) => crate::pipeline::error(tr("Save failed"), &err, cx),
            });
        })
        .detach();
    }

    pub(super) fn action_save_as(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.apply_crop(cx);
        self.finish_text(cx);
        let name = match &self.mode {
            EditorMode::File(p) => p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
            EditorMode::Pipeline | EditorMode::Untitled => "annotated.png".into(),
        };
        let handle = window.window_handle();
        cx.spawn(async move |this, cx| {
            let chosen = cx
                .background_spawn(async move { crate::ui::dialogs::save_file_dialog(tr("Save Image As"), &name, &[(tr("Images"), &["png", "jpg", "webp", "bmp", "tif", "gif"])]) })
                .await;
            match chosen {
                Ok(Some(p)) => {
                    let _ = handle.update(cx, |_, window, cx| this.update(cx, |e, cx| e.save_to(p, false, window, cx)));
                }
                Ok(None) => {}
                Err(e) => cx.update(|cx| crate::pipeline::error(tr("File dialog failed"), &e, cx)),
            }
        })
        .detach();
    }

    pub(super) fn action_copy(&mut self, cx: &mut Context<Self>) {
        self.apply_crop(cx);
        self.finish_text(cx);
        let revision = self.revision;
        let doc = self.doc.clone();
        let this = cx.entity().downgrade();
        copy_doc(doc.clone(), cx, move |cx| {
            let _ = this.update(cx, |e, _| {
                if e.revision == revision {
                    e.dirty = false;
                    e.copied = Some(doc);
                }
            });
            crate::pipeline::notify_text(tr("Image copied to clipboard"), "", cx);
        });
    }

    pub(super) fn action_upload(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // Before anything closes the editor.
        if crate::pipeline::uploads_off(cx) || crate::pipeline::uploader_off(&AppState::config(cx).task, captare_upload::DataKind::Image, cx) {
            return;
        }
        self.apply_crop(cx);
        self.finish_text(cx);
        self.with_output(window, cx, move |e, img, revision, window, cx| {
            log::info!("editor: uploading the image ({}×{})", img.width(), img.height());
            if e.revision != revision || e.editing_now() {
                log::info!("editor: Upload not started, image was edited while rendering");
                crate::pipeline::notify_text(tr("Upload not started"), tr("The image was edited while rendering. Click Upload again."), cx);
                return;
            }
            if matches!(e.mode, EditorMode::Pipeline) || e.prefs.auto_close {
                e.close(Edited::Cancelled, window);
            }
            let this = cx.entity().downgrade();
            let uploaded = move |cx: &mut App| {
                let _ = this.update(cx, |e, _| {
                    // Drawn on meanwhile: that part isn't uploaded.
                    if e.revision == revision {
                        e.dirty = false;
                    }
                });
            };
            crate::pipeline::upload_image(img, uploaded, cx);
        });
    }

    pub(super) fn action_pin(&mut self, window: &Window, cx: &mut Context<Self>) {
        self.apply_crop(cx);
        self.finish_text(cx);
        self.with_output(window, cx, |_, img, _, _, cx| crate::ui::pin::open(img, None, cx));
    }

    /// Print through CUPS (`lp`), like ShareX's "Print image".
    pub(super) fn action_print(&mut self, cx: &mut Context<Self>) {
        self.apply_crop(cx);
        self.finish_text(cx);
        let doc = self.doc.clone();
        let how = AppState::config(cx).print.clone();
        cx.spawn(async move |_, cx| {
            let res = cx
                .background_spawn(async move {
                    let img = doc.render();
                    if how.own_layout {
                        return crate::ui::task_windows::print_image(&img, &how);
                    }
                    // The app's private runtime folder (never the shared temp folder: the
                    // image is the user's screenshot), a fresh name each time, removed
                    // once printing no longer needs it.
                    let dir = captare_core::paths::runtime_dir();
                    captare_core::fsutil::ensure_private_dir(&dir)?;
                    remove_old_prints(&dir);
                    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or_default();
                    let path = dir.join(format!("print-{}-{stamp}.png", std::process::id()));
                    captare_core::fsutil::atomic_write(&path, &captare_image::encode::encode_png(&img)?, 0o600)?;
                    let r = crate::ui::task_windows::print_file(&path);
                    // Windows: the print dialog's app opens the file after the call
                    // returns, so it goes a little later (and leftovers on the next print).
                    #[cfg(windows)]
                    if r.is_ok() {
                        std::thread::spawn(move || {
                            std::thread::sleep(PRINT_FILE_LIFETIME);
                            let _ = std::fs::remove_file(&path);
                        });
                    } else {
                        let _ = std::fs::remove_file(&path);
                    }
                    #[cfg(not(windows))]
                    let _ = std::fs::remove_file(&path);
                    r.map(|()| true)
                })
                .await;
            cx.update(|cx| match res {
                Ok(false) => log::info!("editor: not printed, cancelled"),
                Ok(true) => {
                    log::info!("editor: image sent to the printer");
                    crate::pipeline::notify_text(tr("Sent to the printer"), "", cx)
                }
                Err(e) => crate::pipeline::error(tr("Print failed"), &e, cx),
            });
        })
        .detach();
    }

    /// Open an image file in a new editor window.
    pub(super) fn action_open(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |_, cx| {
            let files = cx.background_spawn(async { crate::ui::dialogs::open_file_dialog(tr("Open Image"), false, false, crate::ui::dialogs::INSERT_IMAGE_FILTER) }).await;
            cx.update(|cx| match files {
                Ok(files) => {
                    if let Some(p) = files.into_iter().next() {
                        open_file(p, cx);
                    }
                }
                Err(e) => crate::pipeline::error(tr("File dialog failed"), &e, cx),
            });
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

/// Render and copy in the background; `copied` runs once the clipboard has the image.
fn copy_doc(doc: Document, cx: &mut App, copied: impl FnOnce(&mut App) + 'static) {
    cx.spawn(async move |cx| {
        let res = cx.background_spawn(async move { captare_image::encode::encode_png(&doc.render()).and_then(captare_capture::clipboard::set_image_png) }).await;
        cx.update(|cx| match res {
            Ok(()) => {
                log::info!("editor: image copied");
                copied(cx)
            }
            Err(e) => crate::pipeline::error(tr("Copy failed"), &e, cx),
        });
    })
    .detach();
}

/// Copy in the background; `copied` runs once the clipboard has the image.
fn copy_image(img: RgbaImage, cx: &mut App, copied: impl FnOnce(&mut App) + 'static) {
    cx.spawn(async move |cx| {
        let res = cx.background_spawn(async move { captare_image::encode::encode_png(&img).and_then(captare_capture::clipboard::set_image_png) }).await;
        cx.update(|cx| match res {
            Ok(()) => {
                log::info!("editor: image copied");
                copied(cx)
            }
            Err(e) => crate::pipeline::error(tr("Copy failed"), &e, cx),
        });
    })
    .detach();
}

/// The format a file is written in, by its name; `None` for types Captare can't write.
fn format_of(path: &Path) -> Option<ImageFormat> {
    Some(match path.extension()?.to_string_lossy().to_lowercase().as_str() {
        "png" => ImageFormat::Png,
        "jpg" | "jpeg" => ImageFormat::Jpeg,
        "webp" => ImageFormat::Webp,
        "bmp" => ImageFormat::Bmp,
        "tif" | "tiff" => ImageFormat::Tiff,
        "gif" => ImageFormat::Gif,
        _ => return None,
    })
}

/// Write an image to the file chosen in a dialog and return where it went. A name that says
/// no type Captare can write gets .png added, and never replaces a file of that name, as the
/// dialog asked about another.
fn write_as(path: &Path, img: &RgbaImage, mut opts: EncodeOptions) -> anyhow::Result<PathBuf> {
    if let Some(format) = format_of(path) {
        opts.format = format;
        captare_core::fsutil::replace(path, &captare_image::encode::encode(img, &opts)?)?;
        return Ok(path.to_path_buf());
    }
    opts.format = ImageFormat::Png;
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(".png");
    Ok(captare_core::fsutil::write_unique(&path.with_file_name(name), &captare_image::encode::encode(img, &opts)?)?)
}

/// Write an edited image over the file it came from and return where it went. A file that
/// one picture can't stand in for (an animation, an icon with several sizes, a type Captare
/// can't write, more than 8 bits per channel or a color profile, which an 8-bit picture
/// without one would lose) is left alone: the image goes to a new `<name>_edited.png` beside it.
pub(crate) fn replace_file(path: &Path, img: &RgbaImage, mut opts: EncodeOptions) -> anyhow::Result<PathBuf> {
    match format_of(path) {
        Some(format) if !captare_image::encode::holds_several(path) && !richer_than_8_bit(path) => {
            opts.format = format;
            captare_core::fsutil::replace(path, &captare_image::encode::encode(img, &opts)?)?;
            Ok(path.to_path_buf())
        }
        _ => {
            opts.format = ImageFormat::Png;
            let stem = path.file_stem().unwrap_or_default().to_string_lossy();
            let beside = path.with_file_name(captare_core::fsutil::sanitize_file_name(&format!("{stem}_edited.png")));
            Ok(captare_core::fsutil::write_unique(&beside, &captare_image::encode::encode(img, &opts)?)?)
        }
    }
}

/// Whether the picture in `path` has more than 8 bits per channel or carries an ICC color
/// profile: writing an edited 8-bit image without a profile over it would lose that.
/// Unreadable files count as plain.
fn richer_than_8_bit(path: &Path) -> bool {
    use image::ImageDecoder as _;
    let check = || -> anyhow::Result<bool> {
        let mut d = image::ImageReader::open(path)?.with_guessed_format()?.into_decoder()?;
        let ct = d.color_type();
        let deep = ct.bytes_per_pixel() / ct.channel_count() > 1;
        Ok(deep || d.icc_profile()?.is_some_and(|p| !p.is_empty()))
    };
    check().unwrap_or_else(|e| {
        log::debug!("can't tell the depth or profile of {}: {e:#}", path.display());
        false
    })
}

/// How long a file handed to the Windows print dialog is kept.
#[cfg(windows)]
const PRINT_FILE_LIFETIME: std::time::Duration = std::time::Duration::from_secs(10 * 60);

/// Remove print files left behind (the app quit before removing them).
fn remove_old_prints(dir: &std::path::Path) {
    #[cfg(windows)]
    let keep = PRINT_FILE_LIFETIME;
    #[cfg(not(windows))]
    let keep = std::time::Duration::ZERO;
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for e in entries.flatten() {
        let name = e.file_name();
        let name = name.to_string_lossy();
        if name.starts_with("print-") && name.ends_with(".png") && e.metadata().and_then(|m| m.modified()).is_ok_and(|t| t.elapsed().is_ok_and(|age| age >= keep)) {
            let _ = std::fs::remove_file(e.path());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_without_a_type_get_one() {
        let dir = std::env::temp_dir().join(format!("captare-save-as-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let img = RgbaImage::from_pixel(8, 8, image::Rgba([200, 0, 0, 255]));
        let save = |name: &str| write_as(&dir.join(name), &img, EncodeOptions::default()).unwrap();
        assert_eq!(save("shot"), dir.join("shot.png"));
        assert_eq!(save("shot.xyz"), dir.join("shot.xyz.png"));
        assert_eq!(save("photo.JPG"), dir.join("photo.JPG"));
        assert_eq!(image::guess_format(&std::fs::read(dir.join("photo.JPG")).unwrap()).unwrap(), image::ImageFormat::Jpeg);
        std::fs::write(dir.join("other.png"), b"kept").unwrap();
        assert_ne!(save("other"), dir.join("other.png"));
        assert_eq!(std::fs::read(dir.join("other.png")).unwrap(), b"kept");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn one_picture_never_replaces_several() {
        let dir = std::env::temp_dir().join(format!("captare-replace-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let img = RgbaImage::from_pixel(8, 8, image::Rgba([200, 0, 0, 255]));
        let save = |name: &str| replace_file(&dir.join(name), &img, EncodeOptions::default()).unwrap();

        let mut gif = Vec::new();
        {
            let mut e = image::codecs::gif::GifEncoder::new(&mut gif);
            e.encode_frame(image::Frame::new(img.clone())).unwrap();
            e.encode_frame(image::Frame::new(RgbaImage::new(8, 8))).unwrap();
        }
        std::fs::write(dir.join("anim.gif"), &gif).unwrap();
        assert_eq!(save("anim.gif"), dir.join("anim_edited.png"));
        assert_eq!(std::fs::read(dir.join("anim.gif")).unwrap(), gif, "the animation is untouched");
        assert!(captare_image::encode::open(&dir.join("anim_edited.png")).is_ok());

        std::fs::write(dir.join("app.ico"), b"icon").unwrap();
        assert_eq!(save("app.ico"), dir.join("app_edited.png"));
        assert_eq!(std::fs::read(dir.join("app.ico")).unwrap(), b"icon");

        // 16 bits per channel, or a color profile: kept, the edit goes beside it.
        let mut deep = Vec::new();
        image::DynamicImage::ImageRgba16(image::ImageBuffer::from_pixel(8, 8, image::Rgba([1000u16, 2000, 3000, 65535])))
            .write_to(&mut std::io::Cursor::new(&mut deep), image::ImageFormat::Png)
            .unwrap();
        std::fs::write(dir.join("deep.png"), &deep).unwrap();
        assert_eq!(save("deep.png"), dir.join("deep_edited.png"));
        assert_eq!(std::fs::read(dir.join("deep.png")).unwrap(), deep);
        let mut profiled = Vec::new();
        {
            use image::ImageEncoder as _;
            let mut enc = image::codecs::png::PngEncoder::new(&mut profiled);
            enc.set_icc_profile(vec![0u8; 128]).unwrap();
            enc.write_image(img.as_raw(), 8, 8, image::ExtendedColorType::Rgba8).unwrap();
        }
        std::fs::write(dir.join("profiled.png"), &profiled).unwrap();
        assert_eq!(save("profiled.png"), dir.join("profiled_edited.png"));
        assert_eq!(std::fs::read(dir.join("profiled.png")).unwrap(), profiled);

        std::fs::write(dir.join("shot.PNG"), captare_image::encode::encode_png(&RgbaImage::new(8, 8)).unwrap()).unwrap();
        assert_eq!(save("shot.PNG"), dir.join("shot.PNG"));
        assert_eq!(captare_image::encode::open(&dir.join("shot.PNG")).unwrap(), img);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
