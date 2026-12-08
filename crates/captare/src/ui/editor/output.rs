//! Finishing the edit (ShareX task buttons): done, save, save as, copy, upload, print,
//! pin, plus New / Open image.

use std::path::Path;

use captare_core::config::ImageFormat;
use captare_image::encode::EncodeOptions;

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

    /// Esc with nothing selected: cancel the task / close the window, the same way as
    /// the close button (asking first when there are unsaved edits).
    pub(super) fn cancel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        window.defer(cx, crate::ui::csd::request_close);
    }

    pub(super) fn action_done(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.finish_text(cx);
        match self.mode.clone() {
            EditorMode::Pipeline => {
                let img = self.output();
                if self.prefs.auto_copy {
                    copy_image(img.clone(), cx, |_| {});
                }
                self.close(Some(img), window);
            }
            EditorMode::File(p) => {
                if self.prefs.auto_copy {
                    copy_image(self.output(), cx, |_| {});
                }
                self.save_to(p, true, window, cx);
            }
            EditorMode::Untitled => self.action_save_as(window, cx),
        }
    }

    pub(super) fn action_save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.mode.clone() {
            EditorMode::File(p) => {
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
        let img = self.output();
        let revision = self.revision;
        let close = self.prefs.auto_close.then(|| window.window_handle());
        let output = &AppState::config(cx).output;
        let opts = EncodeOptions { jpeg_quality: output.jpeg_quality, png_compression: output.png_compression, ..Default::default() };
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_spawn(async move {
                    if own {
                        return replace_file(&path, &img, opts);
                    }
                    write_as(&path, &img, opts)
                })
                .await;
            // Reported even when the window is gone.
            cx.update(|cx| match res {
                Ok(p) => {
                    log::info!("editor: saved {}", p.display());
                    let all_saved = this.update(cx, |e, _| {
                        if own || matches!(e.mode, EditorMode::Untitled) {
                            e.mode = EditorMode::File(p.clone());
                        }
                        // Drawn on while it was being written: that part isn't saved.
                        if e.revision == revision {
                            e.dirty = false;
                        }
                        e.revision == revision && e.text_edit.is_none()
                    });
                    crate::pipeline::notify(tr("Image saved"), p.display().to_string(), Some(p), vec![], cx);
                    if let (Some(w), Ok(true)) = (close, all_saved) {
                        let _ = w.update(cx, |_, window, cx| this.update(cx, |e, _| e.close(None, window)));
                    }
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
        self.finish_text(cx);
        let revision = self.revision;
        let this = cx.entity().downgrade();
        copy_image(self.output(), cx, move |cx| {
            let _ = this.update(cx, |e, _| {
                if e.revision == revision {
                    e.dirty = false;
                }
            });
            crate::pipeline::notify_text(tr("Image copied to clipboard"), "", cx);
        });
    }

    pub(super) fn action_upload(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.finish_text(cx);
        let img = self.output();
        log::info!("editor: uploading the image ({}×{})", img.width(), img.height());
        if matches!(self.mode, EditorMode::Pipeline) || self.prefs.auto_close {
            self.close(None, window);
        }
        let revision = self.revision;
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
                    r
                })
                .await;
            cx.update(|cx| match res {
                Ok(()) => {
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
        captare_core::fsutil::atomic_write(path, &captare_image::encode::encode(img, &opts)?, 0o644)?;
        return Ok(path.to_path_buf());
    }
    opts.format = ImageFormat::Png;
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(".png");
    Ok(captare_core::fsutil::write_unique(&path.with_file_name(name), &captare_image::encode::encode(img, &opts)?)?)
}

/// Write an edited image over the file it came from and return where it went. A file that
/// one picture can't stand in for (an animation, an icon with several sizes, a type Captare
/// can't write) is left alone: the image goes to a new `<name>_edited.png` beside it.
pub(crate) fn replace_file(path: &Path, img: &RgbaImage, mut opts: EncodeOptions) -> anyhow::Result<PathBuf> {
    match format_of(path) {
        Some(format) if !captare_image::encode::holds_several(path) => {
            opts.format = format;
            captare_core::fsutil::atomic_write(path, &captare_image::encode::encode(img, &opts)?, 0o644)?;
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

        std::fs::write(dir.join("shot.PNG"), captare_image::encode::encode_png(&RgbaImage::new(8, 8)).unwrap()).unwrap();
        assert_eq!(save("shot.PNG"), dir.join("shot.PNG"));
        assert_eq!(captare_image::encode::open(&dir.join("shot.PNG")).unwrap(), img);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
