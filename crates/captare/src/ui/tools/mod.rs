//! Tool windows (ShareX "Tools" menu) and small region-based helpers.

use gpui::AppContext as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use captare_core::AfterCaptureTask;
use captare_tools::color::Color;
use captare_tools::hash::Algorithm;
use gpui::{App, Bounds, Context, Entity, ExternalPaths, MouseButton, MouseDownEvent, MouseMoveEvent, RenderImage, Window, canvas, div, point, prelude::*, px, size};
use gpui_ce_elements::editable_text::{EditableTextState, StringStorage, text_area};
use image::RgbaImage;

use crate::i18n::tr;
use crate::pipeline;
use crate::state::AppState;
use crate::theme::{Theme, with_alpha};
use crate::ui::overlay::OverlayMode;
use crate::ui::widgets::*;

mod actions;
mod body;
pub(crate) use body::index_folder;
mod color_picker;
mod recognized;
pub use recognized::open_recognized;
mod monitor_test;
pub(crate) mod options;

pub use actions::*;
pub use monitor_test::monitor_test;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tool {
    UploadText,
    UploadUrl,
    DropZone,
    ShortenUrl,
    ColorPicker,
    Combiner,
    Splitter,
    Thumbnailer,
    VideoConverter,
    VideoThumbnailer,
    QrCode,
    HashChecker,
    DirectoryIndexer,
    ClipboardViewer,
    TextResult,
    Recognized,
}

impl Tool {
    fn title(self) -> &'static str {
        match self {
            Tool::UploadText => tr("Upload Text"),
            Tool::UploadUrl => tr("Upload from URL"),
            Tool::DropZone => tr("Drop Files to Upload"),
            Tool::ShortenUrl => tr("Shorten URL"),
            Tool::ColorPicker => tr("Color Picker"),
            Tool::Combiner => tr("Image Combiner"),
            Tool::Splitter => tr("Image Splitter"),
            Tool::Thumbnailer => tr("Image Thumbnailer"),
            Tool::VideoConverter => tr("Video Converter"),
            Tool::VideoThumbnailer => tr("Video Thumbnailer"),
            Tool::QrCode => tr("QR Code"),
            Tool::HashChecker => tr("Hash Checker"),
            Tool::DirectoryIndexer => tr("Directory Indexer"),
            Tool::ClipboardViewer => tr("Clipboard Viewer"),
            Tool::TextResult => tr("Result"),
            Tool::Recognized => tr("Recognized Text"),
        }
    }
    fn size(self) -> (f32, f32) {
        match self {
            Tool::DropZone => (320.0, 240.0),
            Tool::ColorPicker => (560.0, 470.0),
            Tool::QrCode => (520.0, 560.0),
            Tool::Recognized => (980.0, 600.0),
            Tool::UploadText | Tool::TextResult | Tool::ClipboardViewer => (620.0, 480.0),
            Tool::Combiner | Tool::VideoConverter => (620.0, 520.0),
            Tool::VideoThumbnailer | Tool::DirectoryIndexer => (620.0, 640.0),
            _ => (560.0, 420.0),
        }
    }
}

/// Per-tool mutable state.
#[derive(Default)]
struct S {
    files: Vec<PathBuf>,
    status: String,
    busy: bool,
    progress: Option<f32>,
    /// The running job's own flag: a job whose flag is no longer here was given up.
    cancel: Arc<AtomicBool>,
    result: String,
    image: Option<Arc<RenderImage>>,
    stale: crate::ui::tools_more::Stale,
    image_raw: Option<Arc<RgbaImage>>,
    recognized: recognized::Recognized,
    /// What the Clipboard Viewer shows.
    clipboard: Option<captare_capture::clipboard::ClipboardContent>,
    color: Option<Color>,
    hsv: (f32, f32, f32),
    /// Colors picked, typed or copied before, newest first.
    recent_colors: Vec<Color>,
    algorithm: usize,
    preset: usize,
    video: VideoQuality,
    rows: u32,
    cols: u32,
    /// Hash Checker: compare with a second file, and that file with its hash.
    two_files: bool,
    second: Option<PathBuf>,
    second_hash: String,
    title: String,
    sv_bounds: Bounds<gpui::Pixels>,
    hue_bounds: Bounds<gpui::Pixels>,
}

impl S {
    /// The input of the result shown (or still being worked out) changed.
    fn input_changed(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
        self.cancel = Arc::default();
        self.busy = false;
        self.progress = None;
        self.status.clear();
        self.result.clear();
        self.second_hash.clear();
    }

    /// Show the code of a text, or nothing when there is none.
    fn set_qr(&mut self, img: Option<RgbaImage>) {
        self.stale.push(self.image.take());
        self.image = img.as_ref().map(crate::images::to_render);
        self.image_raw = img.map(Arc::new);
    }
}

impl Drop for ToolView {
    fn drop(&mut self) {
        // Nothing is left to show the job's result or to cancel it.
        self.s.cancel.store(true, Ordering::Relaxed);
    }
}

pub struct ToolView {
    tool: Tool,
    s: S,
    o: options::Options,
    text: Entity<EditableTextState>,
    /// The workflow whose task settings (destinations, after-upload tasks) the window's
    /// uploads and links use: the one of the hotkey that opened it, if any.
    workflow: Option<String>,
}

pub fn open(tool: Tool, cx: &mut App) {
    open_with(tool, |_| {}, cx);
}

/// Open `tool` with `files` loaded.
pub fn open_files(tool: Tool, mut files: Vec<PathBuf>, cx: &mut App) {
    if !matches!(tool, Tool::Combiner | Tool::Thumbnailer) {
        files.truncate(1);
    }
    open_with(tool, move |v| v.s.files = files, cx);
}

/// Open an upload tool for a workflow's hotkey: its uploads use that workflow.
pub fn open_for(tool: Tool, workflow: Option<String>, cx: &mut App) {
    open_with(tool, move |v| v.workflow = workflow, cx);
}

fn open_with(tool: Tool, init: impl FnOnce(&mut ToolView) + 'static, cx: &mut App) {
    let (w, h) = tool.size();
    let opts = crate::ui::window::tool_window_options(tool.title(), w, h, (300.0, 200.0), cx);
    let res = crate::ui::window::open(cx, opts, move |window, cx| {
        crate::ui::window::trace_first_frame(tool.title(), window);
        cx.new(|cx| {
            let mut v = ToolView {
                tool,
                s: S { rows: 2, cols: 2, hsv: (210.0, 0.7, 0.9), ..Default::default() },
                o: options::Options::load(),
                text: cx.new(|cx| EditableTextState::new(StringStorage::default(), cx)),
                workflow: None,
            };
            if tool == Tool::QrCode {
                cx.observe(&v.text, |v: &mut ToolView, _, cx| v.update_qr(cx)).detach();
            }
            if tool == Tool::ColorPicker {
                v.s.recent_colors = color_picker::recent();
                match v.s.recent_colors.first().copied() {
                    Some(c) => v.set_color(c),
                    None => v.s.color = Some(Color::from_hsv(v.s.hsv.0, v.s.hsv.1, v.s.hsv.2)),
                }
            }
            if tool == Tool::ClipboardViewer {
                v.refresh_clipboard(cx);
            }
            init(&mut v);
            // Debug builds only (no-ops in release): preload files / text and run the
            // main action, for visual checks without file dialogs or input injection.
            let files = crate::debug_hooks::files();
            if !files.is_empty() && matches!(tool, Tool::Combiner | Tool::Thumbnailer) {
                v.s.files = files;
            } else if let Some(f) = files.into_iter().next().filter(|_| matches!(tool, Tool::Splitter | Tool::VideoConverter | Tool::VideoThumbnailer | Tool::HashChecker | Tool::DirectoryIndexer)) {
                v.s.files = vec![f];
            }
            if let Some(t) = crate::debug_hooks::value(crate::debug_hooks::TEXT).filter(|_| matches!(tool, Tool::HashChecker | Tool::UploadText | Tool::UploadUrl | Tool::ShortenUrl)) {
                v.text.update(cx, |s, cx| s.emplace(&t, cx));
            }
            if let Some(i) = crate::debug_hooks::parse::<usize>(crate::debug_hooks::OPTION) {
                (v.s.algorithm, v.s.preset, v.o.index.format) = (i.min(Algorithm::all().len() - 1), i.min(captare_tools::video::ConvertPreset::all().len() - 1), i.min(3));
            }
            if crate::debug_hooks::flag(crate::debug_hooks::RUN) {
                cx.spawn(async move |this, cx| this.update(cx, |v, cx| v.run_main(cx))).detach();
            }
            v
        })
    });
    if let Err(e) = res {
        crate::pipeline::error(tr("Cannot open the window"), &e, cx);
    }
}

pub fn open_text_result(title: &str, text: String, cx: &mut App) {
    let title = title.to_string();
    open_with(
        Tool::TextResult,
        move |v| {
            v.s.title = title;
            v.s.result = text;
        },
        cx,
    );
}

/// The Video Converter's options besides the format.
#[derive(Clone, Copy, PartialEq)]
struct VideoQuality {
    /// As a CRF: less is better.
    quality: u32,
    width: Option<u32>,
    fps: Option<u32>,
}

impl Default for VideoQuality {
    fn default() -> Self {
        VideoQuality { quality: 23, width: None, fps: None }
    }
}

pub fn open_qr(text: String, cx: &mut App) {
    open_with(Tool::QrCode, move |v| v.s.result = text, cx);
}

/// A picture to show: scaled down when a side is longer than one texture can be.
pub(crate) fn render_to_fit(img: &RgbaImage) -> Arc<RenderImage> {
    const MAX: u32 = 16384;
    if img.width().max(img.height()) > MAX { crate::images::into_render(captare_image::encode::thumbnail(img, MAX, MAX)) } else { crate::images::to_render(img) }
}

/// Run `one` on every item until cancelled. An item that fails doesn't stop the others:
/// returns the results and what went wrong.
pub(crate) fn each_file<I, T>(items: &[I], path: impl Fn(&I) -> &Path, cancel: &AtomicBool, mut one: impl FnMut(&I) -> anyhow::Result<T>) -> (Vec<T>, Vec<String>) {
    let (mut done, mut failed) = (Vec::new(), Vec::new());
    for i in items {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        match one(i) {
            Ok(t) => done.push(t),
            Err(e) => {
                log::warn!("{}: {e:#}", path(i).display());
                failed.push(format!("{}: {e:#}", path(i).file_name().unwrap_or_default().to_string_lossy()));
            }
        }
    }
    (done, failed)
}

/// Status line of a batch: what was done (left out when nothing was), then what failed.
/// The status of a job that finished after Cancel was pressed: "Cancelled", then what it
/// had done by then.
pub(crate) fn cancelled_status(status: &str) -> String {
    if status.is_empty() { tr("Cancelled").into() } else { format!("{} · {status}", tr("Cancelled")) }
}

pub(crate) fn batch_status(done: String, n: usize, failed: &[String]) -> String {
    let Some(first) = failed.first() else {
        return done;
    };
    let errors = trn!("{n} file failed ({error})", "{n} files failed (first: {error})", failed.len(), error = first);
    if n == 0 { errors } else { format!("{done} · {errors}") }
}

impl ToolView {
    fn set_text(&self, which: &Entity<EditableTextState>, s: &str, cx: &mut Context<Self>) {
        which.update(cx, |t, cx| t.emplace(s, cx));
    }

    fn text_of(&self, which: &Entity<EditableTextState>, cx: &App) -> String {
        which.read(cx).as_str().to_string()
    }

    fn update_qr(&mut self, cx: &mut Context<Self>) {
        let text = self.text_of(&self.text, cx);
        if text.is_empty() {
            self.s.set_qr(None);
            self.s.status.clear();
            cx.notify();
            return;
        }
        match captare_tools::qr::encode(&text, 8, [0, 0, 0, 255], [255, 255, 255, 255]) {
            Ok(img) => {
                self.s.set_qr(Some(img));
                self.s.status.clear();
            }
            Err(e) => {
                // Not the code of the text before.
                self.s.set_qr(None);
                let text = format!("{e:#}");
                // Made again with every key typed: logged once.
                if self.s.status != text {
                    crate::trail::error("cannot make the QR code", &e);
                }
                self.s.status = text;
            }
        }
        cx.notify();
    }

    fn refresh_clipboard(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            // Read and decode off the UI thread: clipboard images can be large.
            let content = cx
                .background_spawn(async {
                    use captare_capture::clipboard::ClipboardContent as C;
                    captare_capture::clipboard::get().map(|c| {
                        let decoded = if let C::Image { data, .. } = &c {
                            let img = captare_image::encode::decode(data).map(|img| {
                                let render = render_to_fit(&img);
                                (img, render)
                            });
                            Some((img, data.len()))
                        } else {
                            None
                        };
                        (c, decoded)
                    })
                })
                .await;
            let _ = this.update(cx, |v, cx| {
                use captare_capture::clipboard::ClipboardContent as C;
                v.s.stale.push(v.s.image.take());
                v.s.image_raw = None;
                v.s.clipboard = content.as_ref().ok().map(|(c, _)| c.clone());
                match content {
                    Ok((C::Text(t), _)) => {
                        v.s.status = trn!("Text · {n} character", "Text · {n} characters", t.chars().count());
                        v.s.result = t;
                    }
                    Ok((C::Image { mime, .. }, Some((decoded, len)))) => {
                        v.s.result.clear();
                        match decoded {
                            Ok((img, render)) => {
                                v.s.status = trf!("Image · {width} × {height} · {mime} · {size}", width = img.width(), height = img.height(), mime, size = human_size(len as u64));
                                v.s.image = Some(render);
                                v.s.image_raw = Some(Arc::new(img));
                            }
                            Err(e) => {
                                crate::trail::error("cannot decode the clipboard image", &e);
                                v.s.status = trf!("Image ({mime}) could not be decoded: {error}", mime, error = format!("{e:#}"))
                            }
                        }
                    }
                    Ok((C::Files(f), _)) => {
                        v.s.status = trn!("{n} file", "{n} files", f.len());
                        v.s.result = f.iter().map(|p| p.display().to_string()).collect::<Vec<_>>().join("\n");
                    }
                    Ok((C::Empty, _)) | Ok((C::Image { .. }, None)) => {
                        v.s.status = tr("Clipboard is empty").into();
                        v.s.result.clear();
                    }
                    Err(e) => {
                        crate::trail::error("cannot read the clipboard", &e);
                        v.s.status = format!("{e:#}")
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn pick_files(&mut self, multiple: bool, directory: bool, filters: crate::ui::dialogs::Filter, replace: bool, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let r = cx.background_spawn(async move { crate::ui::dialogs::open_file_dialog(tr("Choose"), multiple, directory, filters) }).await;
            let _ = this.update(cx, |v, cx| {
                match r {
                    Ok(f) if !f.is_empty() => {
                        if matches!(v.tool, Tool::HashChecker | Tool::DirectoryIndexer) {
                            v.s.input_changed();
                        }
                        if replace {
                            v.s.files = f;
                        } else {
                            v.s.files.extend(f);
                        }
                        v.s.status.clear();
                        v.s.result.clear();
                    }
                    Ok(_) => {}
                    Err(e) => {
                        crate::trail::error("file dialog failed", &e);
                        v.s.status = format!("{e:#}")
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Run a background job with progress, writing a status message when done.
    fn job<T: Send + 'static>(
        &mut self,
        cx: &mut Context<Self>,
        work: impl FnOnce(Arc<AtomicBool>) -> anyhow::Result<T> + Send + 'static,
        done: impl FnOnce(&mut ToolView, T, &mut Context<Self>) + 'static,
    ) {
        if self.s.busy {
            return;
        }
        self.s.busy = true;
        self.s.progress = None;
        self.s.status = tr("Working…").into();
        let cancel = Arc::new(AtomicBool::new(false));
        self.s.cancel = cancel.clone();
        cx.notify();
        let at = std::time::Instant::now();
        cx.spawn(async move |this, cx| {
            let own = cancel.clone();
            let r = cx.background_spawn(async move { work(cancel) }).await;
            log::debug!("tool job {} after {} ms", if r.is_ok() { "done" } else { "failed" }, crate::trail::ms(at));
            let _ = this.update(cx, |v, cx| {
                if !Arc::ptr_eq(&v.s.cancel, &own) {
                    return;
                }
                v.s.busy = false;
                v.s.progress = None;
                match r {
                    Ok(t) => {
                        v.s.status.clear();
                        done(v, t, cx);
                        // A batch stopped with Cancel ends with what it did so far: say
                        // that it was cancelled, not only "Wrote 3 files".
                        if own.load(Ordering::Relaxed) {
                            v.s.status = cancelled_status(&v.s.status);
                        }
                    }
                    // Stopped with Cancel: not a failure.
                    Err(_) if own.load(Ordering::Relaxed) => {
                        log::info!("tool job cancelled");
                        v.s.status = tr("Cancelled").into();
                    }
                    Err(e) => {
                        crate::trail::error("tool failed", &e);
                        v.s.status = trf!("Failed: {error}", error = format!("{e:#}"))
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }
}

impl Render for ToolView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let root = self.render_root(window, cx);
        crate::ui::csd::frame(root, window, cx)
    }
}

impl ToolView {
    fn render_root(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement + gpui::Styled + use<> {
        self.s.stale.drain(window);
        let t = Theme::get(cx).clone();
        let body = self.body(window, cx);
        // The Clipboard Viewer shows its status above the content already.
        let status = if self.tool == Tool::ClipboardViewer { String::new() } else { self.s.status.clone() };
        div()
            .size_full()
            .flex()
            .flex_col()
            .gap_3()
            .p_4()
            .bg(t.bg)
            .text_color(t.text)
            .theme_font(&t)
            .text_size(px(t.font_size))
            .child(div().flex_1().min_h_0().flex().flex_col().child(body))
            .when(!status.is_empty() || self.s.busy, |d| {
                d.child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .text_xs()
                        .text_color(t.text_muted)
                        .when(self.s.busy, |d| d.child(div().flex_none().size(px(8.0)).rounded_full().bg(t.accent)))
                        // Saved paths are long: wrap them inside the window.
                        .child(div().flex_1().min_w_0().line_clamp(3).child(breakable(&status))),
                )
            })
    }
}

use crate::ui::dialogs::{IMAGE_FILTER, VIDEO_FILTER};

/// Show a tool's output in the file manager (not during automated debug runs, where
/// a file manager window would cover the tool being checked).
pub fn reveal(path: PathBuf, cx: &App) {
    if !crate::debug_hooks::flag(crate::debug_hooks::RUN) {
        AppState::get(cx).commands.send(crate::command::Command::RevealPath { path });
    }
}

/// Send an image through the default after-capture tasks (save / copy / upload…).
fn process(img: RgbaImage, cx: &mut App) {
    let task = AppState::config(cx).task.clone();
    pipeline::spawn_process_image(img, task, tr("Task Failed"), cx);
}

/// Download a URL into the private runtime dir (https only unless allowed, size-capped,
/// redirects re-validated hop by hop).
/// File extension for downloaded content: sniffed image format first, then the
/// Content-Type header.
fn extension_for(bytes: &[u8], content_type: Option<&str>) -> Option<&'static str> {
    if let Ok(f) = image::guess_format(bytes) {
        return f.extensions_str().first().copied();
    }
    let ct = content_type?.split(';').next()?.trim().to_ascii_lowercase();
    Some(match ct.as_str() {
        "text/plain" => "txt",
        "text/html" => "html",
        "application/json" => "json",
        "application/pdf" => "pdf",
        "application/zip" => "zip",
        "video/mp4" => "mp4",
        "video/webm" => "webm",
        "audio/mpeg" => "mp3",
        _ => return None,
    })
}

/// Download `url` into a private temporary folder (kept for an hour).
/// When `public_only` is true, loopback, private and link-local hosts (and DNS names that
/// resolve to them) are refused, so a link from a browser or clipboard can't send local
/// resources to an upload host.
pub(crate) fn download(url: &str, settings: &captare_core::config::UploadSettings, cancel: &AtomicBool, public_only: bool) -> anyhow::Result<PathBuf> {
    use std::io::{Read, Write};
    const MAX: u64 = 200 * 1024 * 1024;
    let has_proxy = settings.proxy.as_deref().is_some_and(|p| !p.trim().is_empty());
    let mut current = captare_upload::http::validate_url(url, settings.allow_insecure_http)?;
    if public_only {
        captare_upload::http::check_public(&current, has_proxy)?;
    }
    // Honour the user's proxy like every other request (a proxy/Tor user must not leak
    // their address through this tool).
    let proxy = match settings.proxy.as_deref().map(str::trim).filter(|p| !p.is_empty()) {
        Some(p) => Some(ureq::Proxy::new(p).map_err(|e| anyhow::anyhow!("invalid proxy: {e}"))?),
        None => None,
    };
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .max_redirects(0)
        .timeout_recv_body(Some(std::time::Duration::from_secs(settings.timeout_secs.max(10))))
        .timeout_connect(Some(std::time::Duration::from_secs(20)))
        // Every hop is checked by validate_url / check_redirect (also allows local http).
        .https_only(false)
        .proxy(proxy)
        .user_agent(captare_upload::http::USER_AGENT)
        .tls_config(captare_upload::http::tls_config())
        .build()
        .into();
    for _ in 0..6 {
        let resp = agent.get(current.as_str()).config().http_status_as_error(false).build().call()?;
        let status = resp.status().as_u16();
        log::debug!("{}download: {} answered HTTP {status}", crate::trail::current(), crate::trail::link(current.as_str()));
        if (300..400).contains(&status) {
            let loc = resp.headers().get("location").and_then(|v| v.to_str().ok()).ok_or_else(|| anyhow::anyhow!("redirect without location"))?;
            current = captare_upload::http::check_redirect(&current, loc, settings.allow_insecure_http)?;
            if public_only {
                captare_upload::http::check_public(&current, has_proxy)?;
            }
            continue;
        }
        if !(200..300).contains(&status) {
            anyhow::bail!("server returned HTTP {status}");
        }
        let name = current.path_segments().and_then(|mut s| s.next_back().map(|x| x.to_string())).filter(|n| !n.is_empty()).unwrap_or_else(|| "download".into());
        let name = captare_core::fsutil::sanitize_file_name(&percent_decode(&name));
        let content_type = resp.headers().get("content-type").and_then(|v| v.to_str().ok()).map(str::to_string);
        let dir = captare_core::paths::runtime_dir().join("downloads");
        captare_core::fsutil::ensure_private_dir(&dir)?;
        remove_old_downloads(&dir);
        let temp_path = dir.join(format!(".part-{}", uuid::Uuid::new_v4()));
        struct TempGuard(Option<PathBuf>);
        impl Drop for TempGuard {
            fn drop(&mut self) {
                if let Some(p) = self.0.take() {
                    let _ = std::fs::remove_file(p);
                }
            }
        }
        let mut guard = TempGuard(Some(temp_path.clone()));
        let mut temp = std::fs::File::create_new(&temp_path)?;
        let mut body = resp.into_body().into_with_config().limit(MAX).reader();
        let (mut head, mut written, mut part) = (Vec::with_capacity(64), 0u64, [0u8; 64 * 1024]);
        loop {
            if cancel.load(Ordering::Relaxed) {
                anyhow::bail!("cancelled");
            }
            match body.read(&mut part)? {
                0 => break,
                n => {
                    if head.len() < 64 {
                        let take = (64 - head.len()).min(n);
                        head.extend_from_slice(&part[..take]);
                    }
                    temp.write_all(&part[..n])?;
                    written += n as u64;
                }
            }
        }
        temp.flush()?;
        drop(temp);
        let mut final_name = name;
        if std::path::Path::new(&final_name).extension().is_none()
            && let Some(ext) = extension_for(&head, content_type.as_deref())
        {
            final_name = format!("{final_name}.{ext}");
        }
        let dest = unique_download_path(&dir, &final_name);
        std::fs::rename(&temp_path, &dest)?;
        guard.0 = None;
        log::debug!("{}downloaded {written} bytes ({})", crate::trail::current(), content_type.as_deref().unwrap_or("no type"));
        return Ok(dest);
    }
    anyhow::bail!("too many redirects")
}

/// Pick a non-existing path inside `dir` for `name`.
fn unique_download_path(dir: &std::path::Path, name: &str) -> PathBuf {
    let candidate = dir.join(name);
    if !candidate.exists() {
        return candidate;
    }
    let p = std::path::Path::new(name);
    let stem = p.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "download".into());
    let ext = p.extension().map(|e| format!(".{}", e.to_string_lossy())).unwrap_or_default();
    for i in 2..10_000 {
        let next = dir.join(format!("{stem}_{i}{ext}"));
        if !next.exists() {
            return next;
        }
    }
    dir.join(format!("{stem}_{}{ext}", uuid::Uuid::new_v4()))
}

/// Write `bytes` into the folder of [`download`]. A name without an extension
/// ("…/image?id=3") gets one from the content, so the file is routed to the right
/// destination (image host vs file host).
pub(crate) fn keep_download(name: &str, bytes: &[u8], content_type: Option<&str>) -> anyhow::Result<PathBuf> {
    let mut name = name.to_string();
    if std::path::Path::new(&name).extension().is_none()
        && let Some(ext) = extension_for(bytes, content_type)
    {
        name = format!("{name}.{ext}");
    }
    let dir = captare_core::paths::runtime_dir().join("downloads");
    captare_core::fsutil::ensure_private_dir(&dir)?;
    remove_old_downloads(&dir);
    Ok(captare_core::fsutil::write_unique(&dir.join(name), bytes)?)
}

/// Downloads are only kept until their upload is done; on Windows and macOS the folder
/// isn't cleared at logout, so earlier ones (over an hour old) are removed here.
fn remove_old_downloads(dir: &std::path::Path) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let old = e.metadata().and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok()).is_none_or(|age| age.as_secs() > 3600);
        if old && e.file_type().is_ok_and(|t| t.is_file()) {
            let _ = std::fs::remove_file(e.path());
        }
    }
}

/// `s` with zero-width spaces after path separators and inside long unbroken runs, so
/// hashes, URLs and paths wrap inside their box instead of running past it. Display only.
pub(crate) fn breakable(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + s.len() / 8);
    let mut run = 0;
    for c in s.chars() {
        if run >= 16 {
            out.push('\u{200B}');
            run = 0;
        }
        out.push(c);
        if c.is_whitespace() {
            run = 0;
        } else if matches!(c, '/' | '\\' | '?' | '&') {
            out.push('\u{200B}');
            run = 0;
        } else {
            run += 1;
        }
    }
    out
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        // Byte-wise: slicing the `str` could split a multi-byte character and panic.
        if b[i] == b'%'
            && i + 2 < b.len()
            && let Some(v) = std::str::from_utf8(&b[i + 1..i + 3]).ok().and_then(|h| u8::from_str_radix(h, 16).ok())
        {
            out.push(v);
            i += 3;
            continue;
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_bad_file_does_not_stop_the_batch() {
        let files = ["a.png", "bad.png", "c.png"].map(std::path::PathBuf::from);
        let cancel = AtomicBool::new(false);
        let (done, failed) = each_file(&files, |p| p, &cancel, |p| if p.starts_with("bad.png") { anyhow::bail!("broken") } else { Ok(p.clone()) });
        assert_eq!(done, [files[0].clone(), files[2].clone()]);
        assert_eq!(failed, ["bad.png: broken"]);
        assert_eq!(batch_status("Wrote 2 files".into(), 2, &[]), "Wrote 2 files");
        let s = batch_status("Wrote 2 files".into(), 2, &failed);
        assert!(s.starts_with("Wrote 2 files · ") && s.contains("bad.png: broken"), "{s}");
        assert!(!batch_status("Wrote 0 files".into(), 0, &failed).contains("Wrote"));
        cancel.store(true, Ordering::Relaxed);
        assert!(each_file(&files, |p| p, &cancel, |_| Ok(())).0.is_empty());
    }

    #[test]
    fn a_changed_input_gives_up_the_job() {
        let mut s = S { busy: true, result: "hash of the file before".into(), ..Default::default() };
        let job = s.cancel.clone();
        s.input_changed();
        assert!(job.load(Ordering::Relaxed) && !Arc::ptr_eq(&s.cancel, &job), "its result is dropped");
        assert!(!s.busy && s.result.is_empty() && !s.cancel.load(Ordering::Relaxed));
    }

    #[test]
    fn a_text_without_a_code_leaves_none() {
        let mut s = S::default();
        let code = |t: &str| captare_tools::qr::encode(t, 8, [0, 0, 0, 255], [255, 255, 255, 255]);
        s.set_qr(code("short").ok());
        assert!(s.image.is_some() && s.image_raw.is_some());
        s.set_qr(code(&"x".repeat(5000)).ok());
        assert!(s.image.is_none() && s.image_raw.is_none());
    }

    #[test]
    fn long_pictures_are_shown_smaller() {
        let size = |w, h| {
            let s = render_to_fit(&RgbaImage::new(w, h)).size(0);
            (s.width.0, s.height.0)
        };
        assert_eq!(size(40, 30), (40, 30));
        assert_eq!(size(20, 32768), (10, 16384));
    }

    #[test]
    fn percent_decoding() {
        assert_eq!(percent_decode("a%20b%C3%A9.png"), "a bé.png");
        assert_eq!(percent_decode("100%"), "100%");
        assert_eq!(percent_decode("%zz%4"), "%zz%4");
        // A '%' before a multi-byte character must not panic.
        assert_eq!(percent_decode("%aé"), "%aé");
        assert_eq!(percent_decode("é%41"), "éA");
    }

    #[test]
    fn breakable_inserts_zero_width_spaces() {
        let h = "a".repeat(40);
        let b = breakable(&h);
        assert_eq!(b.matches('\u{200B}').count(), 2);
        assert_eq!(b.replace('\u{200B}', ""), h);
        assert_eq!(breakable("short words stay as they are"), "short words stay as they are");
        assert_eq!(breakable("/a/b"), "/\u{200B}a/\u{200B}b");
    }
}

#[cfg(test)]
mod download_tests {
    #[test]
    fn extension_from_content() {
        let png = captare_image::encode::encode_png(&image::RgbaImage::new(2, 2)).unwrap();
        assert_eq!(super::extension_for(&png, None), Some("png"));
        assert_eq!(super::extension_for(b"hello", Some("text/plain; charset=utf-8")), Some("txt"));
        assert_eq!(super::extension_for(b"??", Some("application/x-unknown")), None);
    }
}
