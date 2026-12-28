//! Windows that interrupt the task pipeline (ShareX's quick task menu, after-capture
//! window, before-upload window and after-upload window).

use std::path::PathBuf;
use std::sync::Arc;

use captare_core::AfterCaptureTask;
use captare_upload::{DataKind, UploadResult};
use futures::channel::oneshot;
use gpui::{App, Bounds, Context, ElementId, FocusHandle, KeyDownEvent, RenderImage, Window, WindowOptions, canvas, div, prelude::*, px, size};
use image::RgbaImage;

use crate::command::Command;
use crate::i18n::tr;
use crate::state::AppState;
use crate::theme::{Theme, with_alpha};
use crate::ui::scroll::scrolls;
use crate::ui::widgets::*;

fn options(title: &str, w: f32, h: f32, cx: &App) -> WindowOptions {
    crate::ui::window::tool_window_options(title, w, h, (420.0, 300.0), cx)
}

fn preview(img: Arc<RenderImage>) -> impl IntoElement {
    canvas(
        |_, _, _| {},
        move |b, _, w, _| {
            let s = img.size(0);
            let (iw, ih) = (s.width.0 as f32, s.height.0 as f32);
            if iw <= 0.0 || ih <= 0.0 {
                return;
            }
            let sc = (f32::from(b.size.width) / iw).min(f32::from(b.size.height) / ih).min(1.0);
            let r = Bounds::centered_at(b.center(), size(px(iw * sc), px(ih * sc)));
            let _ = w.paint_image(b, r, Default::default(), 0.0, img.clone(), 0, false);
        },
    )
    .size_full()
}

// ---------------------------------------------------------------------------------------
// After-capture window / quick task menu

pub struct AfterCaptureView {
    image: Arc<RenderImage>,
    size: (u32, u32),
    tasks: Vec<AfterCaptureTask>,
    quick: bool,
    done: Option<oneshot::Sender<Option<Vec<AfterCaptureTask>>>>,
    focus: FocusHandle,
}

impl AfterCaptureView {
    fn finish(&mut self, result: Option<Vec<AfterCaptureTask>>, window: &mut Window) {
        if let Some(tx) = self.done.take() {
            let _ = tx.send(result);
        }
        window.remove_window();
    }
}

pub(crate) fn selectable(t: AfterCaptureTask) -> bool {
    !matches!(t, AfterCaptureTask::ShowQuickTaskMenu | AfterCaptureTask::ShowAfterCaptureWindow)
}

impl Render for AfterCaptureView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let root = self.render_root(window, cx);
        crate::ui::csd::frame(root, window, cx)
    }
}

impl AfterCaptureView {
    fn render_root(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement + gpui::Styled + use<> {
        let t = Theme::get(cx).clone();
        let mut side = div().id("ac-side").flex().flex_col().gap_1().w(px(300.0)).h_full().p_3().bg(t.bg_alt).border_l_1().border_color(t.border);
        if self.quick {
            side = side.child(div().text_sm().font_weight(gpui::FontWeight::SEMIBOLD).pb_1().child(tr("What should happen with this capture?")));
            let presets = AppState::config(cx).quick_task_presets.clone();
            for (i, p) in presets.into_iter().enumerate() {
                let tasks = p.tasks.clone();
                let hover = t.surface_hover;
                side = side.child(
                    div()
                        .id(ElementId::Name(format!("qt-{i}").into()))
                        .flex()
                        .flex_col()
                        .px_3()
                        .py_2()
                        .rounded(px(t.radius))
                        .bg(t.surface)
                        .border_1()
                        .border_color(with_alpha(t.border, 0.6))
                        .cursor_pointer()
                        .hover(move |s| s.bg(hover))
                        .child(div().text_sm().child(p.name.clone()))
                        .child(div().text_xs().text_color(t.text_muted).child(p.tasks.iter().map(|x| tr(x.label())).collect::<Vec<_>>().join(" · ")))
                        .on_click(cx.listener(move |v, _, w, _| v.finish(Some(tasks.clone()), w))),
                );
            }
            side = side.child(div().pt_2().child(button("ac-custom", tr("Customize…"), ButtonKind::Ghost, &t).on_click(cx.listener(|v, _, _, cx| {
                v.quick = false;
                cx.notify();
            }))))
            .child(div().child(button("ac-edit-quick", tr("Edit Quick Tasks…"), ButtonKind::Ghost, &t).on_click(cx.listener(|_, _, _, cx| {
                AppState::get(cx).commands.send(Command::ShowTaskSettings { page: Some(crate::ui::task_settings::TaskPage::AfterCapture) });
            }))));
        } else {
            side = side.child(div().text_sm().font_weight(gpui::FontWeight::SEMIBOLD).pb_1().child(tr("Tasks for This Capture")));
            let uploads_off = AppState::config(cx).upload.off();
            for task in AfterCaptureTask::all().iter().copied().filter(|x| selectable(*x)) {
                // Greyed out while "Disable Uploads" is on: they wouldn't run.
                if uploads_off && task.uploads() {
                    let s = switch(ElementId::Name(format!("act-{task:?}").into()), false, &t).opacity(0.4).cursor_default();
                    side = side.child(row(tr(task.label()), Some(tr("Uploading is turned off in Settings")), s, &t).opacity(0.6));
                    continue;
                }
                let on = self.tasks.contains(&task);
                side = side.child(row(
                    tr(task.label()),
                    None,
                    switch(ElementId::Name(format!("act-{task:?}").into()), on, &t).on_click(cx.listener(move |v, _, _, cx| {
                        crate::tray::toggle_task(&mut v.tasks, task);
                        cx.notify();
                    })),
                    &t,
                ));
            }
        }
        let (w, h) = self.size;
        div()
            .id("after-capture")
            .track_focus(&self.focus)
            // The Enter that ended the capture, still held, must not choose the tasks too.
            .on_key_down(cx.listener(|v, ev: &KeyDownEvent, w, _| match ev.keystroke.key.as_str() {
                _ if ev.is_held => {}
                "escape" => v.finish(None, w),
                "enter" if !v.quick => {
                    let tasks = v.tasks.clone();
                    v.finish(Some(tasks), w)
                }
                _ => {}
            }))
            .size_full()
            .flex()
            .flex_col()
            .bg(t.bg)
            .text_color(t.text)
            .theme_font(&t)
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .p_3()
                            .flex()
                            .flex_col()
                            .gap_2()
                            .child(div().flex_1().min_h_0().child(preview(self.image.clone())))
                            .child(muted(trf!("{w} × {h} px", w, h), &t)),
                    )
                    .child(scrolls("ac-side", side)),
            )
            .child(
                div()
                    .flex()
                    .justify_end()
                    .gap_2()
                    .p_3()
                    .border_t_1()
                    .border_color(t.border)
                    .child(button("ac-cancel", tr("Cancel"), ButtonKind::Normal, &t).on_click(cx.listener(|v, _, w, _| v.finish(None, w))))
                    .when(!self.quick, |d| {
                        d.child(button("ac-go", tr("Continue"), ButtonKind::Primary, &t).on_click(cx.listener(|v, _, w, _| {
                            let tasks = v.tasks.clone();
                            v.finish(Some(tasks), w)
                        })))
                    }),
            )
    }
}

/// Let the user choose the tasks for this capture. Resolves to `None` when cancelled.
pub fn after_capture_window(image: Arc<RgbaImage>, tasks: Vec<AfterCaptureTask>, quick_menu: bool, cx: &mut App) -> oneshot::Receiver<Option<Vec<AfterCaptureTask>>> {
    let (tx, rx) = oneshot::channel();
    let render = crate::images::to_render(&captare_image::encode::thumbnail(&image, 1200, 900));
    let size = image.dimensions();
    let tasks: Vec<_> = tasks.into_iter().filter(|t| selectable(*t)).collect();
    let opts = options(if quick_menu { tr("Quick Tasks") } else { tr("After Capture") }, 880.0, 560.0, cx);
    let res = crate::ui::window::open(cx, opts, move |window, cx| {
        let view = cx.new(|cx| AfterCaptureView { image: render, size, tasks, quick: quick_menu, done: Some(tx), focus: cx.focus_handle() });
        let fh = view.read(cx).focus.clone();
        fh.focus(window, cx);
        let v2 = view.clone();
        crate::ui::csd::on_close(window, cx, move |_, cx| {
            v2.update(cx, |v, _| {
                if let Some(tx) = v.done.take() {
                    let _ = tx.send(None);
                }
            });
            true
        });
        view
    });
    if let Err(e) = res {
        crate::pipeline::error(tr("Cannot open the After Capture window"), &e, cx);
    }
    rx
}

// ---------------------------------------------------------------------------------------
// Before-upload window

pub struct BeforeUploadView {
    image: Option<Arc<RenderImage>>,
    name: String,
    kind: DataKind,
    /// The destination that was set when the window opened.
    configured: String,
    dest: String,
    done: Option<oneshot::Sender<Option<(String, String)>>>,
    focus: FocusHandle,
    /// The File Name field, once drawn. Its state can only be looked up while drawing.
    field: Option<gpui::Entity<gpui_ce_elements::editable_text::EditableTextState>>,
}

/// `typed` with the extension of `original` when it has not got it ("bug report" for
/// "shot.png" uploads as "bug report.png"): hosts store and serve the file by its name.
fn with_extension_of(typed: &str, original: &str) -> String {
    match std::path::Path::new(original).extension() {
        Some(ext) if !std::path::Path::new(typed).extension().is_some_and(|e| e.eq_ignore_ascii_case(ext)) => format!("{typed}.{}", ext.to_string_lossy()),
        _ => typed.to_string(),
    }
}

impl BeforeUploadView {
    fn finish(&mut self, ok: bool, window: &mut Window, cx: &mut Context<Self>) {
        let typed = self.field.as_ref().map(|f| f.read(cx).as_str().trim().to_string()).unwrap_or_default();
        let name = if typed.is_empty() { self.name.clone() } else { with_extension_of(&captare_core::fsutil::sanitize_file_name(&typed), &self.name) };
        if let Some(tx) = self.done.take() {
            let _ = tx.send(ok.then(|| (name, self.dest.clone())));
        }
        window.remove_window();
    }
}

impl Render for BeforeUploadView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let root = self.render_root(window, cx);
        crate::ui::csd::frame(root, window, cx)
    }
}

impl BeforeUploadView {
    fn render_root(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement + gpui::Styled + use<> {
        let t = Theme::get(cx).clone();
        let (field, name_el) = text_field(ElementId::Name("bu-name".into()), self.name.clone(), tr("File Name"), window, cx);
        self.field = Some(field);
        let registry = AppState::get(cx).registry.clone();
        let mut list = div().id("bu-dests").flex().flex_col().gap_0p5().flex_1().min_h_0();
        // The configured destination comes first, where it is seen without scrolling.
        let mut uploaders = registry.list(self.kind);
        uploaders.sort_by_key(|u| u.id() != self.configured);
        for u in uploaders {
            let id = u.id();
            let sel = id == self.dest;
            let hover = t.surface_hover;
            let id2 = id.clone();
            list = list.child(
                div()
                    .id(ElementId::Name(format!("bu-{id}").into()))
                    .px_3()
                    .py_1p5()
                    .rounded(px(t.radius))
                    .text_sm()
                    .cursor_pointer()
                    .when(sel, |d| d.bg(t.selection_bg()))
                    .when(!sel, |d| d.hover(move |s| s.bg(hover)))
                    .child(u.name())
                    .on_click(cx.listener(move |v, _, _, cx| {
                        v.dest = id2.clone();
                        cx.notify();
                    })),
            );
        }
        div()
            .id("before-upload")
            .track_focus(&self.focus)
            // A held Enter (the one that ended the capture) must not upload unasked.
            .on_key_down(cx.listener(|v, ev: &KeyDownEvent, w, cx| match ev.keystroke.key.as_str() {
                _ if ev.is_held => {}
                "escape" => v.finish(false, w, cx),
                "enter" => v.finish(true, w, cx),
                _ => {}
            }))
            .size_full()
            .flex()
            .flex_col()
            .gap_3()
            .p_4()
            .bg(t.bg)
            .text_color(t.text)
            .theme_font(&t)
            .child(heading(tr("Upload"), &t))
            .child(
                div().flex().gap_3().flex_1().min_h_0().children(self.image.clone().map(|img| div().w(px(240.0)).h_full().child(preview(img)))).child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .child(div().text_xs().text_color(t.text_muted).child(tr("FILE NAME")))
                        .child(name_el)
                        .child(div().text_xs().text_color(t.text_muted).pt_2().child(tr("DESTINATION")))
                        .child(scrolls("bu-dests", list)),
                ),
            )
            .child(
                div()
                    .flex()
                    .justify_end()
                    .gap_2()
                    .child(button("bu-cancel", tr("Cancel"), ButtonKind::Normal, &t).on_click(cx.listener(|v, _, w, cx| v.finish(false, w, cx))))
                    .child(button("bu-go", tr("Upload"), ButtonKind::Primary, &t).on_click(cx.listener(|v, _, w, cx| v.finish(true, w, cx)))),
            )
    }
}

/// Confirm file name and destination. Resolves to `(file_name, destination_id)`.
pub fn before_upload_window(image: Option<&RgbaImage>, name: String, kind: DataKind, dest: String, cx: &mut App) -> oneshot::Receiver<Option<(String, String)>> {
    let (tx, rx) = oneshot::channel();
    let image = image.map(|i| crate::images::to_render(&captare_image::encode::thumbnail(i, 480, 360)));
    let opts = options(tr("Upload"), 720.0, 480.0, cx);
    let res = crate::ui::window::open(cx, opts, move |window, cx| {
        let view = cx.new(|cx| BeforeUploadView { image, name, kind, configured: dest.clone(), dest, done: Some(tx), focus: cx.focus_handle(), field: None });
        let fh = view.read(cx).focus.clone();
        fh.focus(window, cx);
        let v2 = view.clone();
        crate::ui::csd::on_close(window, cx, move |_, cx| {
            v2.update(cx, |v, _| {
                if let Some(tx) = v.done.take() {
                    let _ = tx.send(None);
                }
            });
            true
        });
        view
    });
    if let Err(e) = res {
        crate::pipeline::error(tr("Cannot open the Upload window"), &e, cx);
    }
    rx
}

// ---------------------------------------------------------------------------------------
// After-upload window

pub struct AfterUploadView {
    result: UploadResult,
    image: Option<Arc<RenderImage>>,
    /// The uploaded file (`None` for text and links).
    file: Option<PathBuf>,
    file_name: Option<String>,
    is_image: bool,
    copied: Option<&'static str>,
    /// Made on the first frame, for Esc (closes the window like the other task windows).
    focus: Option<FocusHandle>,
}

impl Render for AfterUploadView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let root = self.render_root(window, cx);
        crate::ui::csd::frame(root, window, cx)
    }
}

impl AfterUploadView {
    /// What the copy formats are filled in with.
    fn vars(&self) -> captare_core::result_format::ResultVars {
        let r = &self.result;
        captare_core::result_format::ResultVars {
            url: r.url.clone(),
            short_url: r.short_url.clone(),
            thumbnail_url: r.thumbnail_url.clone(),
            deletion_url: r.deletion_url.clone(),
            file: self.file.clone(),
            file_name: self.file_name.clone(),
            upload_time: None,
        }
    }

    fn render_root(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement + gpui::Styled + use<> {
        let t = Theme::get(cx).clone();
        let focus = match &self.focus {
            Some(f) => f.clone(),
            None => {
                let f = cx.focus_handle();
                f.focus(window, cx);
                self.focus = Some(f.clone());
                f
            }
        };
        let r = self.result.clone();
        let link_row = |id: &'static str, label: &'static str, value: Option<String>, cx: &mut Context<Self>| {
            value.map(|v| {
                let v2 = v.clone();
                let v3 = v.clone();
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(div().w(px(100.0)).flex_none().text_xs().text_color(t.text_muted).child(label))
                    .child(div().flex_1().min_w_0().truncate().text_sm().font_family(crate::theme::mono_font()).child(v))
                    .child(icon_button("copy", tr("Copy"), &t).id(ElementId::Name(format!("au-copy-{id}").into())).on_click(cx.listener(move |view, _, _, cx| {
                        AppState::get(cx).commands.send(Command::CopyText { text: v2.clone() });
                        view.copied = Some(id);
                        cx.notify();
                    })))
                    .child(icon_button("open", tr("Open"), &t).id(ElementId::Name(format!("au-open-{id}").into())).on_click(move |_, _, cx| {
                        AppState::get(cx).commands.send(Command::OpenUrl { url: v3.clone() });
                    }))
            })
        };
        let best = r.short_url.clone().or(r.url.clone());
        let mut share = div().flex().flex_wrap().gap_1();
        if let Some(u) = best.clone() {
            for svc in AppState::get(cx).registry.share_targets() {
                let u = u.clone();
                let id = svc.id;
                share = share.child(button(ElementId::Name(format!("share-{id}").into()), svc.name, ButtonKind::Normal, &t).on_click(move |_, _, cx| {
                    let (id, u) = (id.to_string(), u.clone());
                    cx.spawn(async move |cx| {
                        if let Err(e) = crate::pipeline::share_with(Some(id), u, cx).await {
                            cx.update(|cx| crate::pipeline::error(tr("Share failed"), &e, cx));
                        }
                    })
                    .detach();
                }));
            }
        }
        // Copy the link in another format: the ready-made ones that apply, then the user's.
        let vars = self.vars();
        let is_image = self.is_image && self.file.is_some();
        let mut formats: Vec<(String, String)> = {
            use captare_core::result_format::LinkFormat as L;
            [L::MarkdownLink, L::MarkdownImage, L::MarkdownLinkedThumbnail, L::HtmlLink, L::HtmlImage, L::HtmlLinkedThumbnail, L::ForumLink, L::ForumImage, L::ForumLinkedThumbnail, L::WikiImage, L::WikiLinkedThumbnail, L::LocalPath]
                .into_iter()
                .filter_map(|f| f.render(&vars, is_image).map(|s| (tr(f.label()).to_string(), s)))
                .collect()
        };
        for f in AppState::config(cx).upload.copy_formats.iter().take(32) {
            let s = captare_core::result_format::expand(&f.format, &vars);
            if !s.is_empty() {
                formats.push((if f.name.trim().is_empty() { f.format.clone() } else { f.name.clone() }, s));
            }
        }
        let mut copy_as = div().flex().flex_wrap().gap_1();
        for (i, (label, text)) in formats.into_iter().enumerate() {
            copy_as = copy_as.child(button(ElementId::Name(format!("au-fmt-{i}").into()), label, ButtonKind::Normal, &t).on_click(cx.listener(move |view, _, _, cx| {
                AppState::get(cx).commands.send(Command::CopyText { text: text.clone() });
                view.copied = Some("format");
                cx.notify();
            })));
        }
        let qr_url = best.clone();
        // Many copy formats or sharing services: this part scrolls, the buttons below stay.
        let body = div()
            .id("au-body")
            .flex()
            .flex_col()
            .gap_3()
            .flex_1()
            .min_h_0()
            .child(
                div().flex().flex_none().gap_3().children(self.image.clone().map(|img| div().w(px(200.0)).h(px(140.0)).flex_none().rounded_md().bg(t.bg_alt).child(preview(img)))).child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .children(link_row("short", tr("Short Link"), r.short_url.clone(), cx))
                        .children(link_row("url", tr("Link"), r.url.clone(), cx))
                        .children(link_row("thumb", tr("Thumbnail"), r.thumbnail_url.clone(), cx))
                        .children(link_row("del", tr("Deletion Link"), r.deletion_url.clone(), cx))
                        .children(self.copied.map(|_| badge(tr("Copied to clipboard"), t.success))),
                ),
            )
            .when(best.is_some(), |d| d.child(div().text_xs().text_color(t.text_muted).child(tr("COPY AS"))).child(copy_as.flex_none()))
            .when(best.is_some(), |d| d.child(div().text_xs().text_color(t.text_muted).child(tr("SHARE"))).child(share.flex_none()));
        div()
            .track_focus(&focus)
            .on_key_down(|ev: &KeyDownEvent, w, _| {
                if ev.keystroke.key == "escape" && !ev.is_held {
                    w.remove_window();
                }
            })
            .size_full()
            .flex()
            .flex_col()
            .gap_3()
            .p_4()
            .bg(t.bg)
            .text_color(t.text)
            .theme_font(&t)
            .child(div().flex().items_center().gap_2().child(icon("check", t.success, 20.0)).child(heading(trf!("Uploaded to {host}", host = r.host), &t)))
            .child(scrolls("au-body", body))
            .child(
                div()
                    .flex()
                    .flex_none()
                    .justify_end()
                    .gap_2()
                    .when_some(qr_url, |d, u| {
                        d.child(icon_text_button("au-qr", "qr", tr("QR Code"), ButtonKind::Normal, &t).on_click(move |_, _, cx| crate::ui::tools::open_qr(u.clone(), cx)))
                    })
                    .child(button("au-close", tr("Close"), ButtonKind::Primary, &t).on_click(|_, w, _| w.remove_window())),
            )
    }
}

pub fn after_upload_window(result: UploadResult, file: Option<PathBuf>, file_name: Option<String>, is_image: bool, cx: &mut App) {
    let opts = options(tr("Upload finished"), 680.0, 560.0, cx);
    let image = file.clone().filter(|_| is_image);
    match crate::ui::window::open(cx, opts, move |_, cx| cx.new(|_| AfterUploadView { result, image: None, file, file_name, is_image, copied: None, focus: None })) {
        // The preview is decoded in the background and appears when ready.
        Ok(h) => {
            let after = crate::state::AppState::config(cx).upload.close_window_after;
            if after > 0 {
                cx.spawn(async move |cx| {
                    cx.background_executor().timer(std::time::Duration::from_secs(after.into())).await;
                    // Not from under the user's hands: it goes once the pointer has left.
                    while h.update(cx, |_, w, _| w.is_window_hovered()).unwrap_or(false) {
                        cx.background_executor().timer(std::time::Duration::from_secs(2)).await;
                    }
                    let _ = h.update(cx, |_, w, _| w.remove_window());
                })
                .detach();
            }
            if let Some(p) = image {
                cx.spawn(async move |cx| {
                    let thumb = cx
                        .background_spawn(async move { captare_image::encode::open(&p).inspect_err(|e| log::debug!("no preview of {}: {e:#}", p.display())).ok().map(|i| crate::images::to_render(&captare_image::encode::thumbnail(&i, 400, 280))) })
                        .await;
                    let _ = h.update(cx, |v, _, cx| {
                        v.image = thumb;
                        cx.notify();
                    });
                })
                .detach();
            }
        }
        Err(e) => crate::pipeline::error(tr("Cannot open the After Upload window"), &e, cx),
    }
}

/// Print a file: on Windows through the system print dialog (the app registered for
/// printing the file type); elsewhere to the default printer with CUPS `lp` (argv only,
/// no shell). Windows: the printing app reads the file afterwards, so callers must not
/// delete it right away.
#[cfg(windows)]
pub fn print_file(path: &std::path::Path) -> anyhow::Result<()> {
    captare_capture::print_file(path)
}

/// Print the picture in `path` as Settings says; `deleted_soon`: the file goes right after.
/// `Ok(false)`: the user cancelled it.
pub fn print_picture(path: &std::path::Path, s: &captare_core::config::PrintSettings, deleted_soon: bool) -> anyhow::Result<bool> {
    if s.own_layout {
        let img = captare_image::encode::open(path)?;
        return print_image(&img, s);
    }
    if deleted_soon { print_before_delete(path) } else { print_file(path) }.map(|()| true)
}

/// Print `img` with the layout chosen in Settings.
pub fn print_image(img: &RgbaImage, s: &captare_core::config::PrintSettings) -> anyhow::Result<bool> {
    let layout = captare_capture::print::Layout { margin_mm: s.margin_mm, rotate: s.rotate, shrink: s.shrink, enlarge: s.enlarge, center: s.center };
    captare_capture::print::print(img, &layout, s.ask, "Captare")
}

/// Print a file that is about to be deleted: on Windows from a private copy that stays a
/// while, since the printing app reads the file after this returns.
pub fn print_before_delete(path: &std::path::Path) -> anyhow::Result<()> {
    #[cfg(windows)]
    {
        let dir = captare_core::paths::runtime_dir();
        captare_core::fsutil::ensure_private_dir(&dir)?;
        // Named as the editor's print files, whose leftovers it removes.
        let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or_default();
        let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("png");
        let copy = dir.join(format!("print-{}-{stamp}.{ext}", std::process::id()));
        std::fs::copy(path, &copy)?;
        let r = print_file(&copy);
        let keep = std::time::Duration::from_secs(if r.is_ok() { 600 } else { 0 });
        std::thread::spawn(move || {
            std::thread::sleep(keep);
            let _ = std::fs::remove_file(&copy);
        });
        r
    }
    #[cfg(not(windows))]
    print_file(path)
}

/// Print a file to the default printer with CUPS `lp` (argv only, no shell). `lp` has
/// handed the file to the spooler when it returns.
#[cfg(not(windows))]
pub fn print_file(path: &std::path::Path) -> anyhow::Result<()> {
    let lp = captare_tools::proc::find_executable("lp").ok_or_else(|| anyhow::anyhow!("printing needs CUPS (`lp`), which was not found"))?;
    let out = std::process::Command::new(lp).arg("--").arg(path).stdin(std::process::Stdio::null()).output()?;
    if !out.status.success() {
        anyhow::bail!("lp failed: {}", String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_typed_before_the_upload_keeps_the_extension() {
        assert_eq!(with_extension_of("bug report", "2026-12-21_shot.png"), "bug report.png");
        assert_eq!(with_extension_of("bug.PNG", "shot.png"), "bug.PNG");
        assert_eq!(with_extension_of("v1.2", "clip.mp4"), "v1.2.mp4");
        assert_eq!(with_extension_of("notes", "README"), "notes");
    }

    #[test]
    fn copy_formats_know_the_file_of_any_upload() {
        let view = |file: Option<&str>, name: &str| AfterUploadView {
            result: UploadResult::with_url("Host", "https://h.example/1", ""),
            image: None,
            file: file.map(PathBuf::from),
            file_name: Some(name.into()),
            is_image: false,
            copied: None,
            focus: None,
        };
        let expand = |v: AfterUploadView| captare_core::result_format::expand("$filename: $url", &v.vars());
        assert_eq!(expand(view(Some("/home/user/clip.mp4"), "clip.mp4")), "clip.mp4: https://h.example/1");
        assert_eq!(expand(view(None, "Text")), "Text: https://h.example/1");
    }
}
