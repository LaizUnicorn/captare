//! The pages of the Task Settings window. Each shows the settings in force (`c`) and
//! changes them through the window's target, so the same page edits the defaults and a
//! hotkey's own settings.

use std::sync::Mutex;
use std::time::{Duration, Instant};

use captare_core::config::{CaptureResolution, Corner, ImageFormat, MagnifierShape, NotificationStyle, OcrEngine, PngCompression, ProgressNotification, RecordingBorderStyle, RegionClick, RegionSettings, ResolutionFilter, ScrollWith, SnapInside, SoundSettings, ToastScreen, VideoCodec, VideoEncoder, VideoFormat};

/// The choices of the Resolution rows.
fn resolutions() -> [(CaptureResolution, &'static str); 5] {
    [(CaptureResolution::Native, tr("Screen")), (CaptureResolution::X1_5, "1.5×"), (CaptureResolution::X2, "2×"), (CaptureResolution::X3, "3×"), (CaptureResolution::X4, "4×")]
}

/// The choices of the Enlarge With rows.
fn resolution_filters() -> [(ResolutionFilter, &'static str); 2] {
    [(ResolutionFilter::Sharp, tr("Sharp")), (ResolutionFilter::Smooth, tr("Smooth"))]
}
use captare_core::task::IfExists;
use captare_core::{AfterCaptureTask, AfterUploadTask};

use super::menus::Pick;
use super::*;
use crate::ui::main_window::setting_rows::block;

/// The video encoders offered here (each system has its own).
fn encoders() -> Vec<(VideoEncoder, &'static str)> {
    #[cfg_attr(target_os = "macos", allow(unused_mut))]
    let mut v = vec![(VideoEncoder::Auto, tr("Auto")), (VideoEncoder::Software, tr("Software"))];
    #[cfg(windows)]
    v.extend([(VideoEncoder::Nvenc, "NVIDIA"), (VideoEncoder::Amf, "AMD"), (VideoEncoder::Qsv, "Intel")]);
    #[cfg(target_os = "linux")]
    v.extend([(VideoEncoder::Vaapi, "VA-API"), (VideoEncoder::Nvenc, "NVENC")]);
    v
}

/// Whether Tesseract is installed, looked up again every few seconds while the page is open.
fn tesseract_installed() -> bool {
    static CACHE: Mutex<Option<(Instant, bool)>> = Mutex::new(None);
    let mut c = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    match *c {
        Some((at, v)) if at.elapsed() < Duration::from_secs(10) => v,
        _ => {
            let v = captare_tools::ocr::is_available();
            *c = Some((Instant::now(), v));
            v
        }
    }
}

/// The frame rates offered for videos and for animations.
pub(crate) const FRAME_RATES: &[u32] = &[15, 24, 30, 60, 120, 144, 165, 240];
pub(crate) const ANIMATED_FRAME_RATES: &[u32] = &[10, 15, 20, 25, 30, 60, 120, 144, 165, 240];

/// What a frame-rate list shows: "30 fps", or "Current Monitor" with its rate when all
/// monitors have the same one.
fn frame_rate_label(fixed: u32, monitor: bool) -> String {
    if !monitor {
        return trf!("{n} fps", n = fixed);
    }
    match crate::ui::window::known_layout().map(|l| l.refresh_rates().into_iter().map(|(hz, _)| hz).collect::<Vec<_>>()).as_deref() {
        Some([hz]) => trf!("Current Monitor ({n} Hz)", n = hz),
        _ => tr("Current Monitor").to_string(),
    }
}

/// GIF's fastest: delays are counted in hundredths of a second, and players slow down
/// anything under two.
const GIF_MAX_FPS: u32 = captare_capture::record::GIF_MAX_FPS;

/// Windows OCR languages (tag, name), read once: they change only when language packs do.
fn windows_ocr_languages() -> &'static [(String, String)] {
    static L: std::sync::OnceLock<Vec<(String, String)>> = std::sync::OnceLock::new();
    L.get_or_init(captare_tools::ocr_windows::languages)
}

/// Common region sizes offered as Alt-snap presets (custom ones can be set in the config).
const SNAP_PRESETS: &[[u32; 2]] = &[[640, 480], [800, 600], [1024, 768], [1280, 720], [1366, 768], [1600, 900], [1920, 1080], [2560, 1440], [1080, 1080], [1080, 1920]];

/// Presets for the screenshot subfolder template (anything else is a custom template).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FolderLayout {
    Month,
    Week,
    Year,
    Custom,
}

impl FolderLayout {
    fn detect(template: &str) -> Self {
        match template.trim() {
            "%y-%mo" => Self::Month,
            "%y" => Self::Year,
            t if t.starts_with("%y-%mo/") && t.contains("%wy") && !t[7..].contains('/') => Self::Week,
            _ => Self::Custom,
        }
    }

    /// The subfolder template for this layout: `2026-11`, `2026-11/Week 48`, `2026`.
    fn template(self) -> Option<String> {
        Some(match self {
            Self::Month => "%y-%mo".into(),
            // The folder word follows the interface language at the time it is chosen.
            Self::Week => format!("%y-%mo/{} %wy", tr("Week")),
            Self::Year => "%y".into(),
            Self::Custom => return None,
        })
    }
}

/// Add `item` to the list, or take it out.
fn flip<T: PartialEq>(list: &mut Vec<T>, item: T) {
    if let Some(i) = list.iter().position(|x| *x == item) {
        list.remove(i);
    } else {
        list.push(item);
    }
}

/// `now` moved one step of `by` in direction `dir`, kept in range.
fn stepped(now: u32, dir: i64, by: i64, min: i64, max: i64) -> u32 {
    (now as i64 + dir * by).clamp(min, max) as u32
}

/// One side of the thumbnail's size, 16 pixels at a time; 0 (automatic) only while the
/// other side has a size.
fn thumb(now: u32, other: u32, dir: i64, shift: bool) -> u32 {
    let next = stepped(now, dir, if shift { 64 } else { 16 }, 0, 2048);
    if next < 16 && other == 0 { 16 } else { next }
}

/// "x, y, width, height" as it is typed for the custom region.
fn region_of(typed: &str) -> Option<[i32; 4]> {
    let n: Vec<i32> = typed.split([',', ' ', ';', '×', 'x']).filter(|s| !s.is_empty()).map(|s| s.parse().ok()).collect::<Option<_>>()?;
    let r: [i32; 4] = n.try_into().ok()?;
    (r[2] > 0 && r[3] > 0).then_some(r)
}

/// Seconds between automatic captures: "45 s", "5 min", "1 h 30 min".
fn interval_label(secs: u32) -> String {
    match (secs / 3600, secs % 3600 / 60, secs % 60) {
        (0, 0, s) => trf!("{n} s", n = s),
        (0, m, 0) => trf!("{n} min", n = m),
        (h, m, s) => format!("{h}:{m:02}:{s:02}"),
    }
}

/// The next interval: finer steps for short ones.
fn next_interval(now: u32, dir: i64, shift: bool) -> u32 {
    let at = if dir < 0 { now.saturating_sub(1) } else { now };
    let by = match at {
        0..60 => if shift { 10 } else { 1 },
        60..600 => if shift { 60 } else { 30 },
        _ => if shift { 1800 } else { 300 },
    };
    stepped(now, dir, by, 1, 24 * 3600)
}

fn wide(field: gpui::Div) -> gpui::Div {
    div().w(px(440.0)).max_w_full().child(field)
}

/// What a mouse button does in the region selection.
pub(super) fn region_click(a: RegionClick) -> &'static str {
    match a {
        RegionClick::Nothing => tr("Nothing"),
        RegionClick::Back => tr("Undo, Then Cancel"),
        RegionClick::Cancel => tr("Cancel the Capture"),
        RegionClick::CaptureFullscreen => tr("Capture the Whole Screen"),
        RegionClick::CaptureMonitor => tr("Capture This Monitor"),
        RegionClick::CaptureLastRegion => tr("Capture the Last Region"),
        RegionClick::SwapToolType => tr("Swap Select / Rectangle Tool"),
        RegionClick::CaptureSelection => tr("Capture the Current Selection"),
    }
}

impl TaskWindow {
    pub(super) fn page_cards(&mut self, page: TaskPage, c: &Config, t: &Theme, window: &mut Window, cx: &mut Context<Self>) -> Vec<Rows> {
        match page {
            TaskPage::Task => self.hotkey_page(t, window, cx),
            TaskPage::AfterCapture => self.after_capture(c, t, window, cx),
            TaskPage::AfterUpload => self.after_upload(c, t, window, cx),
            TaskPage::Destinations => self.destinations(c, t, window, cx),
            TaskPage::Files => self.files(c, t, window, cx),
            TaskPage::Notifications => self.notifications(c, t, window, cx),
            TaskPage::Image => self.image(c, t, window, cx),
            TaskPage::Effects => self.effects(c, t, cx),
            TaskPage::Capture => self.screenshot(c, t, window, cx),
            TaskPage::Region => self.region(&c.region, t, window, cx),
            TaskPage::Recording => self.recording(c, t, window, cx),
            TaskPage::Scrolling => self.scrolling(c, t, window, cx),
            TaskPage::Ocr => self.ocr(c, t, window, cx),
            TaskPage::Pin => self.pin(c, t, cx),
            TaskPage::Upload => self.uploads(c, t, window, cx),
            TaskPage::Actions => self.actions(c, t, window, cx),
            TaskPage::WatchFolders => self.watch_folders(c, t, window, cx),
        }
    }

    fn defaults(&self) -> bool {
        self.target == Target::Defaults
    }

    /// What the hotkey does, its name and whether it is on.
    fn hotkey_page(&mut self, t: &Theme, window: &mut Window, cx: &mut Context<Self>) -> Vec<Rows> {
        let Some((i, w)) = self.target.index(AppState::config(cx)).and_then(|i| Some((i, AppState::config(cx).workflows.get(i)?.clone()))) else { return vec![] };
        let (edited, name) = edited_text_field("ts-name".into(), &w.name, tr("Name").into(), window, cx);
        if let Some(now) = edited {
            if let Some(w) = AppState::get_mut(cx).config.workflows.get_mut(i) {
                w.name = now.clone();
            }
            AppState::get_mut(cx).config.workflow_renamed(&w.name, &now);
            self.target = Target::Workflow(i, now);
            crate::ui::main_window::save_soon(cx);
            notify_after_draw(cx);
        }
        let duplicate = AppState::config(cx).workflows.iter().filter(|o| o.name == w.name).count() > 1;
        let target = self.target.clone();
        let own = TaskGroup::ALL.iter().any(|g| AppState::config(cx).workflow_has_own(i, *g));
        let shortcut = w.shortcut.clone().filter(|s| !s.is_empty()).unwrap_or_else(|| tr("None").into());
        vec![
            card(Some(tr("Hotkey")), t)
                .child(row(tr("Task"), Some(tr("What this hotkey does")), self.pick(Pick::Task, crate::i18n::action_label(&w.action), t, cx), t))
                .child(row(tr("Name"), None, div().w(px(300.0)).max_w_full().child(name), t))
                .when(duplicate, |d| d.child(div().pb_2().text_xs().text_color(t.danger).child(tr("Another workflow has this name: shortcuts and `workflow:<name>` run the first one."))))
                .child(row(tr("Shortcut"), Some(tr("Change it in Hotkey Settings")), muted(shortcut, t), t))
                .child(row(
                    tr("Enabled"),
                    None,
                    switch("ts-enabled", w.enabled, t).on_click(move |_, _, cx| {
                        AppState::update_config(cx, |c| {
                            if let Some(w) = target.index(c).and_then(|i| c.workflows.get_mut(i)) {
                                w.enabled = !w.enabled;
                            }
                        });
                        crate::ui::main_window::shortcuts_changed(cx);
                    }),
                    t,
                )),
            card(None, t).child(div().child(muted(
                if own {
                    tr("Pages with a dot have settings of their own for this hotkey. All others use the default task settings.")
                } else {
                    tr("This hotkey uses the default task settings. Turn on \"Use Own Settings for This Hotkey\" on any page to change them for this hotkey only.")
                },
                t,
            ))),
        ]
    }

    fn after_capture(&mut self, c: &Config, t: &Theme, window: &mut Window, cx: &mut Context<Self>) -> Vec<Rows> {
        let no_action = !c.actions.iter().any(|a| a.enabled);
        let mut list = card(Some(tr("After Capture")), t).child(div().pb_1().child(muted(tr("What happens after each capture, in order."), t)));
        for &task in AfterCaptureTask::all() {
            let on = c.task.after_capture.contains(&task);
            list = list.child(row(tr(task.label()), None, self.toggle(&format!("ac-{task:?}"), on, TaskGroup::AfterCapture, move |c| crate::tray::toggle_task(&mut c.task.after_capture, task), t), t));
            if task == AfterCaptureTask::RunActions && on && no_action {
                list = list.child(div().pb_2().text_xs().text_color(t.warning).child(tr("No custom action is turned on. Add one on the Actions page.")));
            }
        }
        let mut cards = vec![list];
        if self.defaults() {
            cards.push(self.quick_tasks(c, t, window, cx));
            cards.push(self.printing(c, t, window, cx));
        }
        cards
    }

    /// The choices of the Quick Task menu.
    fn quick_tasks(&mut self, c: &Config, t: &Theme, window: &mut Window, cx: &mut Context<Self>) -> Rows {
        use TaskGroup::AfterCapture as G;
        let n = c.quick_task_presets.len();
        let mut d = card(Some(tr("Quick Tasks")), t).child(div().pb_1().child(muted(tr("The choices offered after a capture when \"Show Quick Task Menu\" is on."), t)));
        for (i, p) in c.quick_task_presets.iter().enumerate() {
            let set_name = move |c: &mut Config, v| {
                if let Some(p) = c.quick_task_presets.get_mut(i) {
                    p.name = v;
                }
            };
            let name = self.text(&format!("qt-name-{i}"), p.name.clone(), tr("Name"), G, set_name, window, cx);
            let does = p.tasks.iter().map(|x| tr(x.label())).collect::<Vec<_>>().join(" · ");
            let pick = self.pick(Pick::Quick(i), if does.is_empty() { tr("Nothing").to_string() } else { does.clone() }, t, cx).w_full().max_w_full();
            let step = |ic: &'static str, tip: &'static str, what: &str, to: Option<usize>| {
                let target = self.target.clone();
                icon_button(ic, tip, t).id(ElementId::Name(format!("ts-qt-{what}-{i}").into())).when(to.is_none(), |b| b.opacity(0.3)).when_some(to, |b, to| {
                    b.on_click(move |_, _, cx| {
                        target.edit(G, |c| if i.max(to) < c.quick_task_presets.len() { c.quick_task_presets.swap(i, to) }, cx)
                    })
                })
            };
            let target = self.target.clone();
            let remove = move |c: &mut Config| {
                if i < c.quick_task_presets.len() {
                    c.quick_task_presets.remove(i);
                }
            };
            let line = div()
                .flex()
                .items_center()
                .gap_2()
                .py_1()
                .child(div().w(px(180.0)).flex_none().child(name))
                .child(div().flex_1().min_w_0().child(pick))
                .child(step("chevron-up", tr("Move Up"), "up", i.checked_sub(1)))
                .child(step("chevron-down", tr("Move Down"), "down", Some(i + 1).filter(|to| *to < n)))
                .child(icon_button("trash", tr("Remove"), t).id(ElementId::Name(format!("ts-qt-del-{i}").into())).on_click(move |_, _, cx| target.edit(G, remove, cx)));
            d = d.child(block(format!("{} {does}", p.name), line));
        }
        let (add, back) = (self.target.clone(), self.target.clone());
        let new = |c: &mut Config| c.quick_task_presets.push(captare_core::config::QuickTaskPreset { name: tr("New Quick Task").into(), tasks: vec![captare_core::AfterCaptureTask::SaveImageToFile] });
        d.child(block(
            format!("{} {}", tr("Add Quick Task"), tr("Reset")),
            div()
                .pt_1()
                .flex()
                .gap_2()
                .when(n < 20, |d| d.child(button("ts-qt-add", tr("Add Quick Task"), ButtonKind::Normal, t).on_click(move |_, _, cx| add.edit(G, new, cx))))
                .when(c.quick_task_presets != captare_core::config::QuickTaskPreset::defaults(), |d| {
                    d.child(button("ts-qt-reset", tr("Reset"), ButtonKind::Ghost, t).on_click(move |_, _, cx| back.edit(G, |c| c.quick_task_presets = captare_core::config::QuickTaskPreset::defaults(), cx)))
                }),
        ))
    }

    /// How "Send Image to Printer" and the editor's Print lay out the page.
    fn printing(&mut self, c: &Config, t: &Theme, window: &mut Window, cx: &mut Context<Self>) -> Rows {
        use TaskGroup::AfterCapture as G;
        let p = &c.print;
        let own = fold("ts-print", p.own_layout, window, cx);
        card(Some(tr("Printing")), t)
            .child(row(
                tr("Choose the Page Layout Here"),
                Some(if cfg!(windows) { tr("Print with the options below. Off: Windows' own print window lays the page out") } else { tr("Print with the options below. Off: the printing system lays the page out") }),
                self.toggle("print-own", p.own_layout, G, |c| c.print.own_layout = !c.print.own_layout, t),
                t,
            ))
            .group(own, true, |d| {
                d.when(cfg!(windows), |d| {
                    d.child(row(tr("Ask for the Printer"), Some(tr("Off: prints on the default printer right away")), self.toggle("print-ask", p.ask, G, |c| c.print.ask = !c.print.ask, t), t))
                })
                .child(row(
                    tr("Margins"),
                    None,
                    self.step("print-margin", trf!("{n} mm", n = p.margin_mm), 70.0, G, |c, dir, shift| c.print.margin_mm = (c.print.margin_mm + dir as f32 * if shift { 5.0 } else { 1.0 }).clamp(0.0, 100.0), t, cx),
                    t,
                ))
                .child(row(tr("Rotate to Fit the Page"), Some(tr("Wide pictures are turned sideways on upright paper")), self.toggle("print-rotate", p.rotate, G, |c| c.print.rotate = !c.print.rotate, t), t))
                .child(row(tr("Shrink to Fit the Page"), Some(tr("Off: large pictures keep their size and are cut at the edge")), self.toggle("print-shrink", p.shrink, G, |c| c.print.shrink = !c.print.shrink, t), t))
                .child(row(tr("Enlarge to Fill the Page"), None, self.toggle("print-enlarge", p.enlarge, G, |c| c.print.enlarge = !c.print.enlarge, t), t))
                .child(row(tr("Center on the Page"), None, self.toggle("print-center", p.center, G, |c| c.print.center = !c.print.center, t), t))
            })
    }

    fn after_upload(&mut self, c: &Config, t: &Theme, window: &mut Window, cx: &mut Context<Self>) -> Vec<Rows> {
        use TaskGroup::AfterUpload as G;
        let mut list = card(Some(tr("After Upload")), t).child(div().pb_1().child(muted(tr("What happens after a file is uploaded, in order."), t)));
        for &task in AfterUploadTask::all() {
            list = list.child(row(tr(task.label()), None, self.toggle(&format!("au-{task:?}"), c.task.after_upload.contains(&task), G, move |c| flip(&mut c.task.after_upload, task), t), t));
        }
        let o = &c.task.output;
        let copy = self.text("lf-copy", o.clipboard_format.clone(), "$result", G, |c, v| c.task.output.clipboard_format = v, window, cx);
        let open = self.text("lf-open", o.open_url_format.clone(), "$result", G, |c, v| c.task.output.open_url_format = v, window, cx);
        let note = self.text("lf-note", o.notification_format.clone(), "$result", G, |c, v| c.task.output.notification_format = v, window, cx);
        let pattern = self.text("lf-re", o.url_replace_pattern.clone(), "^https://bucket\\.example\\.com/", G, |c, v| c.task.output.url_replace_pattern = v, window, cx);
        let with = self.text("lf-with", o.url_replace_with.clone(), "https://cdn.example.com/", G, |c, v| c.task.output.url_replace_with = v, window, cx);
        let bad = (!o.url_replace_pattern.trim().is_empty()).then(|| o.apply_rules("https://a.invalid/").err()).flatten();
        let auto = if o.auto_shorten_length == 0 { tr("Off").to_string() } else { trf!("Over {n} characters", n = o.auto_shorten_length) };
        let links = card(Some(tr("Link Format")), t)
            .child(div().pb_1().child(muted(tr("$result is the short link, else the link, else the file. Also: $url, $shorturl, $thumbnailurl, $deletionurl, $filepath, $filename, $filenamenoext, $folderpath, $foldername, $uploadtime, the date codes of file names, and %n for a new line."), t)))
            .child(row(tr("Copied to the Clipboard"), Some(tr("By the \"Copy URL to Clipboard\" task")), wide(copy), t))
            .child(row(tr("Opened"), Some(tr("By the \"Open URL\" task")), wide(open), t))
            .child(row(tr("Notification Text"), None, wide(note), t))
            .child(row(tr("Rewrite Links Matching"), Some(tr("A regular expression; leave empty to keep links as they are")), wide(pattern), t))
            .children(bad.map(|e| div().pb_2().text_xs().text_color(t.danger).child(trf!("Not a valid regular expression: {e}", e = e.lines().last().unwrap_or_default().to_string()))))
            .child(row(tr("Replace With"), Some(tr("$1, $2… put back what the groups matched")), wide(with), t))
            .child(row(tr("Force HTTPS"), Some(tr("Turn http:// links into https://")), self.toggle("lf-https", o.force_https, G, |c| c.task.output.force_https = !c.task.output.force_https, t), t))
            .child(row(
                tr("Shorten Long Links"),
                Some(tr("Shorten links longer than this even without the \"Shorten URL\" task")),
                self.step("lf-auto", auto, 150.0, G, |c, dir, shift| c.task.output.auto_shorten_length = stepped(c.task.output.auto_shorten_length, dir, if shift { 100 } else { 10 }, 0, 2000), t, cx),
                t,
            ));
        let mut cards = vec![list, links];
        if self.defaults() {
            let service = if c.share_service == "custom_template" {
                tr("Custom URL Template").to_string()
            } else {
                AppState::get(cx).registry.share_targets().into_iter().find(|s| s.id == c.share_service).map_or_else(|| c.share_service.clone(), |s| s.name)
            };
            let custom_url = self.text("share-custom-url", c.upload.custom_share_url.clone(), "https://example.com/share?u={url}", G, |c, v| c.upload.custom_share_url = v, window, cx);
            cards.push(
                card(Some(tr("Share URL")), t)
                    .child(row(tr("Service"), Some(tr("Service opened by the \"Share URL\" task")), self.pick(Pick::Share, service, t, cx), t))
                    .child(row(tr("Custom URL Template"), Some(tr("Include {url} or $url$ (http/https only); then pick Custom URL Template above")), wide(custom_url), t)),
            );
            cards.push(self.copy_formats(c, t, window, cx));
        }
        cards
    }

    /// The user's own copy formats, offered in History and the After Upload window.
    fn copy_formats(&mut self, c: &Config, t: &Theme, window: &mut Window, cx: &mut Context<Self>) -> Rows {
        use TaskGroup::Upload as G;
        let count = c.upload.copy_formats.len();
        let mut d = card(Some(tr("Your Copy Formats")), t).child(div().pb_1().child(muted(tr("Extra \"Copy\" choices in History and the After Upload window, with the same variables."), t)));
        for (i, f) in c.upload.copy_formats.iter().enumerate() {
            let set_name = move |c: &mut Config, v| {
                if let Some(f) = c.upload.copy_formats.get_mut(i) {
                    f.name = v;
                }
            };
            let set_format = move |c: &mut Config, v| {
                if let Some(f) = c.upload.copy_formats.get_mut(i) {
                    f.format = v;
                }
            };
            let name = self.text(&format!("cf-name-{i}"), f.name.clone(), tr("Name"), G, set_name, window, cx);
            let fmt = self.text(&format!("cf-fmt-{i}"), f.format.clone(), "[$filename]($url)", G, set_format, window, cx);
            let target = self.target.clone();
            let remove = move |c: &mut Config| {
                if i < c.upload.copy_formats.len() {
                    c.upload.copy_formats.remove(i);
                }
            };
            let line = div().flex().items_center().gap_2().py_1().child(div().w(px(140.0)).flex_none().child(name)).child(div().flex_1().min_w_0().child(fmt)).child(
                icon_button("trash", tr("Remove"), t).id(ElementId::Name(format!("ts-cf-del-{i}").into())).on_click(move |_, _, cx| target.edit(G, remove, cx)),
            );
            d = d.child(block(format!("{} {}", f.name, f.format), line));
        }
        let target = self.target.clone();
        d.when(count < 32, |d| {
            let add = |c: &mut Config| c.upload.copy_formats.push(captare_core::result_format::CopyFormat { name: String::new(), format: "$url".into() });
            d.child(block(tr("Add Format"), div().pt_1().flex().child(button("ts-cf-add", tr("Add Format"), ButtonKind::Normal, t).on_click(move |_, _, cx| target.edit(G, add, cx)))))
        })
    }

    fn destinations(&mut self, c: &Config, t: &Theme, window: &mut Window, cx: &mut Context<Self>) -> Vec<Rows> {
        let registry = AppState::get(cx).registry.clone();
        let name = |id: &str| if id.is_empty() { tr("None").to_string() } else { registry.get(id).map(|u| u.name()).unwrap_or_else(|| id.to_string()) };
        let task = &c.task;
        let kinds = [
            (0u8, tr("Images"), &task.image_destination, &task.fallbacks.image),
            (1, tr("Text"), &task.text_destination, &task.fallbacks.text),
            (2, tr("Files"), &task.file_destination, &task.fallbacks.file),
            (3, tr("URL Shortener"), &task.url_shortener, &task.fallbacks.url),
        ];
        let mut main = card(Some(tr("Destinations")), t);
        let mut fallbacks = card(Some(tr("Fallbacks When an Upload Fails")), t);
        for (k, label, id, list) in kinds {
            main = main.child(row(label, None, self.pick(Pick::Dest(k), name(id), t, cx), t));
            let shown = if list.is_empty() { tr("None").to_string() } else { list.iter().map(|f| name(f)).collect::<Vec<_>>().join(", ") };
            fallbacks = fallbacks.child(row(label, None, self.pick(Pick::Fallback(k), shown, t, cx), t));
        }
        main = main.child(row(
            tr("Accounts and Servers"),
            Some(tr("Sign in and set up destinations in Destination Settings")),
            button("ts-dest-setup", tr("Open"), ButtonKind::Normal, t).on_click(|_, _, cx| crate::ui::main_window::show(Some(crate::command::Page::Destinations), cx)),
            t,
        ));
        vec![main, self.by_type(c, t, window, cx), fallbacks]
    }

    /// File types with a destination of their own.
    fn by_type(&mut self, c: &Config, t: &Theme, window: &mut Window, cx: &mut Context<Self>) -> Rows {
        use TaskGroup::Destinations as G;
        let mut d = card(Some(tr("By File Type")), t).child(div().pb_1().child(muted(tr("Files of these types go to a destination of their own, for example mp4, mov to a video host. It has no fallbacks."), t)));
        for (i, r) in c.task.by_type.iter().enumerate() {
            let set = move |c: &mut Config, v| {
                if let Some(r) = c.task.by_type.get_mut(i) {
                    r.types = v;
                }
            };
            let types = self.text(&format!("route-{i}"), r.types.clone(), "mp4, mov", G, set, window, cx);
            let name = match r.destination.as_str() {
                "" => tr("Choose…").to_string(),
                id => AppState::get(cx).registry.get(id).map_or_else(|| id.to_string(), |u| u.name()),
            };
            let target = self.target.clone();
            let remove = move |c: &mut Config| {
                if i < c.task.by_type.len() {
                    c.task.by_type.remove(i);
                }
            };
            let line = div().flex().items_center().gap_2().py_1().child(div().flex_1().min_w_0().child(types)).child(self.pick(Pick::TypeRoute(i), name, t, cx)).child(
                icon_button("trash", tr("Remove"), t).id(ElementId::Name(format!("ts-route-del-{i}").into())).on_click(move |_, _, cx| target.edit(G, remove, cx)),
            );
            d = d.child(block(r.types.clone(), line));
        }
        let target = self.target.clone();
        d.when(c.task.by_type.len() < 32, |d| {
            let add = |c: &mut Config| c.task.by_type.push(Default::default());
            d.child(block(tr("Add File Types"), div().pt_1().flex().child(button("ts-route-add", tr("Add File Types"), ButtonKind::Normal, t).on_click(move |_, _, cx| target.edit(G, add, cx)))))
        })
    }

    fn files(&mut self, c: &Config, t: &Theme, window: &mut Window, cx: &mut Context<Self>) -> Vec<Rows> {
        use TaskGroup::Files as G;
        let dir = Folder {
            key: "dir",
            title: tr("Screenshots Folder"),
            current: c.output.screenshots_dir.display().to_string(),
            placeholder: "~/Pictures/Captare",
            group: G,
            set: |c, d| c.output.screenshots_dir = d,
            default: captare_core::paths::default_screenshots_dir,
        };
        let dir = self.folder(dir, t, window, cx);
        let second = self.defaults().then(|| {
            let f = Folder {
                key: "dir2",
                title: tr("Second Folder"),
                current: c.output.second_dir.display().to_string(),
                placeholder: tr("Captare's own folder"),
                group: G,
                set: |c, d| c.output.second_dir = d,
                default: Default::default,
            };
            self.folder(f, t, window, cx)
        });
        let sub = self.text("sub", c.task.subfolder_template.clone(), "%y-%mo", G, |c, v| c.task.subfolder_template = v, window, cx);
        let name = self.text("fname", c.task.filename_template.clone(), captare_core::task::DEFAULT_FILENAME_TEMPLATE, G, |c, v| c.task.filename_template = v, window, cx);
        let window_name = self.text("wfname", c.task.window_filename_template.clone(), tr("The same"), G, |c, v| c.task.window_filename_template = v, window, cx);
        let window_sub = self.text("wsub", c.task.window_subfolder_template.clone(), tr("The same"), G, |c, v| c.task.window_subfolder_template = v, window, cx);
        let next = c.output.auto_increment + 1;
        let preview = {
            let ctx = captare_core::naming::NameContext { width: Some(1920), height: Some(1080), window_title: Some("Window".into()), process_name: Some("firefox".into()), auto_increment: next, read_files: true, name: None };
            let s = captare_core::naming::expand(&c.task.subfolder_template, &ctx);
            let n = captare_core::naming::file_name(&c.task.filename_template, &ctx);
            format!("{}/{}{}.{}", c.output.screenshots_dir.display(), if s.is_empty() { String::new() } else { format!("{s}/") }, n, c.output.format.extension())
        };
        let layout = |c: &mut Config, l: FolderLayout| {
            if let Some(tpl) = l.template() {
                c.task.subfolder_template = tpl;
            }
        };
        vec![card(Some(tr("File Naming")), t)
            .child(row(tr("Folder"), None, dir, t))
            .children(second.map(|s| row(tr("Second Folder"), Some(tr("Captures and recordings go here while the first folder can't be written to, such as a drive that isn't connected")), s, t)))
            .child(row(
                tr("Organize Folders"),
                Some(tr("Group screenshots into a folder per month, per week inside each month, or per year")),
                self.choose("layout", &[(FolderLayout::Month, tr("Month")), (FolderLayout::Week, tr("Week")), (FolderLayout::Year, tr("Year"))], &FolderLayout::detect(&c.task.subfolder_template), G, layout, t),
                t,
            ))
            .child(row(tr("Subfolder"), Some(tr("%y year · %mo month · %wy week · %d day")), wide(sub), t))
            .child(row(tr("File Name"), Some(tr("%pn program · %h %mi %s time · %ra{6} random · %t window title (%t{40}: its start) · %i{4} counter · %radjective%ranimal such as BraveFox")), wide(name), t))
            .child(div().w_full().min_w_0().pb_2().text_xs().text_color(t.text_muted).truncate().child(preview))
            .child(row(tr("File Name of Window Captures"), Some(tr("When empty, they are named like the others")), wide(window_name), t))
            .child(row(tr("Subfolder of Window Captures"), Some(tr("Such as %pn for a folder per program")), wide(window_sub), t))
            .child(row(
                tr("If the File Exists"),
                Some(if cfg!(windows) { tr("For screenshots. A replaced file goes to the Recycle Bin") } else { tr("For screenshots. A replaced file goes to the trash") }),
                self.choose("exists", &[(IfExists::KeepBoth, tr("Keep Both")), (IfExists::Ask, tr("Ask")), (IfExists::Replace, tr("Replace")), (IfExists::Skip, tr("Don't Save"))], &c.task.if_exists, G, |c, v| c.task.if_exists = v, t),
                t,
            ))
            .child(row(
                tr("Save Text as a File"),
                Some(tr("Recognized text, text from QR codes and text you upload is saved with your captures. Text sent as a secret (OneTimeSecret, PrivateBin) is not")),
                self.toggle("save-text", c.text_files.save_text, G, |c| c.text_files.save_text = !c.text_files.save_text, t),
                t,
            ))
            .when(c.text_files.save_text, |d| {
                let types = captare_core::config::TextFileType::ALL.map(|k| (k, text_type_label(k)));
                d.child(row(tr("Text File Type"), None, self.choose("text-type", &types, &c.text_files.text_type, G, |c, v| c.text_files.text_type = v, t), t))
            })
            .child(row(
                tr("Save Links as Files"),
                Some(tr("Shortened links and links from QR codes are saved as files that open them")),
                self.toggle("save-links", c.text_files.save_links, G, |c| c.text_files.save_links = !c.text_files.save_links, t),
                t,
            ))
            .when(c.text_files.save_links, |d| {
                let types = captare_core::config::LinkFileType::ALL.map(|k| (k, link_type_label(k)));
                d.child(row(
                    tr("Link File Type"),
                    Some(tr("URL opens on Windows, WEBLOC on macOS, DESKTOP on Linux, HTML everywhere")),
                    self.choose("link-type", &types, &c.text_files.link_type, G, |c, v| c.text_files.link_type = v, t),
                    t,
                ))
            })
            // One counter for all captures.
            .when(self.defaults(), |d| {
                let offset = c.output.name_utc_offset;
                d.child(row(
                    tr("Time in Names"),
                    None,
                    self.choose("name-zone", &[(false, tr("This Computer's")), (true, tr("Another Time Zone"))], &offset.is_some(), G, |c, other| c.output.name_utc_offset = other.then_some(0), t),
                    t,
                ))
                .when_some(offset, |d, m| {
                    d.child(row(
                        tr("Time Zone"),
                        Some(tr("Hours and minutes from UTC")),
                        self.step("name-offset", format!("UTC{}{}:{:02}", if m < 0 { "-" } else { "+" }, m.abs() / 60, m.abs() % 60), 90.0, G, |c, dir, shift| {
                            c.output.name_utc_offset = c.output.name_utc_offset.map(|m| (m + dir as i32 * if shift { 60 } else { 15 }).clamp(-12 * 60, 14 * 60))
                        }, t, cx),
                        t,
                    ))
                })
                .child(row(
                    tr("Next Counter Number"),
                    Some(tr("What %i stands for in the next file name")),
                    self.step("counter", next.to_string(), 64.0, G, |c, dir, shift| c.output.auto_increment = c.output.auto_increment.saturating_add_signed(dir * if shift { 10 } else { 1 }), t, cx),
                    t,
                ))
            })]
    }

    fn notifications(&mut self, c: &Config, t: &Theme, window: &mut Window, cx: &mut Context<Self>) -> Vec<Rows> {
        use TaskGroup::Notifications as G;
        let n = &c.notifications;
        let captare = n.style == NotificationStyle::Captare;
        let shown = fold("ts-notif", c.general.show_notifications, window, cx);
        let progress_fold = fold("ts-notif-progress", captare && n.auto_hide && n.progress != ProgressNotification::Off, window, cx);
        let (own_fold, hide_fold) = (fold("ts-notif-own", captare, window, cx), fold("ts-notif-hide", n.auto_hide, window, cx));
        let target = self.target.clone();
        let test = button("ts-notif-test", tr("Show a Test Notification"), ButtonKind::Normal, t).on_click(move |_, _, cx| {
            let task = target.settings(AppState::config(cx)).task;
            let path = captare_core::paths::config_file();
            let actions = vec![(crate::command::Command::RevealPath { path }, tr("Show in Folder"))];
            crate::pipeline::notify_for(&task, tr("Test notification"), tr("This is how Captare's notifications look."), None, None, actions, cx);
        });
        let longer = |c: &mut Config, dir: i64, shift: bool| {
            let s = c.notifications.duration + dir as f32 * if shift { 5.0 } else { 0.5 };
            c.notifications.duration = (s * 2.0).round().clamp(1.0, 240.0) / 2.0;
        };
        let sounds = fold("ts-sounds", c.general.play_sounds, window, cx);
        let s = &c.general.sounds;
        let capture = self.sound("capture", &s.capture_file, None, |s| &mut s.capture_file, t);
        let finished = self.sound("finished", &s.finished_file, Some((s.finished, |s| s.finished = !s.finished)), |s| &mut s.finished_file, t);
        let action = self.sound("action", &s.action_file, Some((s.action, |s| s.action = !s.action)), |s| &mut s.action_file, t);
        let failed = self.sound("error", &s.error_file, Some((s.error, |s| s.error = !s.error)), |s| &mut s.error_file, t);
        // 0 (until done), then 2 to 600 seconds.
        let progress_longer = |c: &mut Config, dir: i64, shift: bool| {
            let s = c.notifications.progress_duration as i64 + dir * if shift { 10 } else { 1 };
            c.notifications.progress_duration = if s < 2 && dir < 0 { 0.0 } else { s.clamp(2, 600) as f32 };
        };
        vec![card(Some(tr("Notifications")), t)
            .child(row(tr("Notifications"), Some(tr("Desktop notifications after captures, uploads and errors")), self.toggle("notif", c.general.show_notifications, G, |c| c.general.show_notifications = !c.general.show_notifications, t), t))
            .when(captare_capture::notify::cached_available() == Some(false), |d| {
                d.child(div().pb_2().text_xs().text_color(t.warning).child(tr("No notification server is running, so notifications can't be shown; errors open in a window instead. Install one (dunst, mako or swaync) if your desktop has none.")))
            })
            .group(shown, false, |g| {
                g.child(row(
                    tr("Style"),
                    Some(if captare && !crate::ui::toast::available() {
                        tr("This desktop cannot place Captare's pop-ups, so its own notifications are used")
                    } else {
                        tr("Captare's pop-up shows a preview and acts on clicks; the system's follows your desktop")
                    }),
                    self.choose("notif-style", &[(NotificationStyle::Captare, tr("Captare")), (NotificationStyle::System, tr("System"))], &n.style, G, |c, v| c.notifications.style = v, t),
                    t,
                ))
                .group(own_fold, false, |g| {
                    g.child(row(tr("Position"), None, self.pick(Pick::Placement, crate::ui::toast::placement_label(n.placement), t, cx), t))
                        .child(row(
                            tr("Screen"),
                            None,
                            self.choose("notif-screen", &[(ToastScreen::Primary, tr("Main Screen")), (ToastScreen::Pointer, tr("Screen with the Pointer"))], &n.screen, G, |c, v| c.notifications.screen = v, t),
                            t,
                        ))
                        .child(row(tr("Close by Itself"), Some(tr("Off: it stays until clicked")), self.toggle("notif-autohide", n.auto_hide, G, |c| c.notifications.auto_hide = !c.notifications.auto_hide, t), t))
                        .group(hide_fold, false, |d| {
                            d.child(row(
                                tr("Shown For"),
                                Some(tr("Seconds before it fades; it stays while the pointer is over it")),
                                self.step("notif-dur", format!("{:.1} s", n.duration), 52.0, G, longer, t, cx),
                                t,
                            ))
                            .child(row(
                                tr("Fade Out"),
                                None,
                                self.step("notif-fade", format!("{:.1} s", n.fade), 52.0, G, |c, dir, _| c.notifications.fade = ((c.notifications.fade + dir as f32 * 0.5) * 2.0).round().clamp(0.0, 20.0) / 2.0, t, cx),
                                t,
                            ))
                        })
                        .child(row(tr("Width"), None, self.step("notif-width", format!("{} px", n.width), 64.0, G, |c, dir, _| c.notifications.width = stepped(c.notifications.width, dir, 20, 260, 720), t, cx), t))
                        .child(row(tr("Left Click"), None, self.pick(Pick::Click(0), crate::ui::toast::action_label(n.left_click), t, cx), t))
                        .child(row(tr("Right Click"), None, self.pick(Pick::Click(1), crate::ui::toast::action_label(n.right_click), t, cx), t))
                        .child(row(tr("Middle Click"), None, self.pick(Pick::Click(2), crate::ui::toast::action_label(n.middle_click), t, cx), t))
                        .child(row(
                            tr("Buttons"),
                            Some(tr("On pop-ups about a capture or an upload, in the order you tick them")),
                            self.pick(Pick::Buttons, if n.buttons.is_empty() { tr("Automatic").to_string() } else { n.buttons.iter().map(|a| crate::ui::toast::action_label(*a)).collect::<Vec<_>>().join(", ") }, t, cx),
                            t,
                        ))
                })
                .child(row(
                    tr("Progress of Big Files"),
                    Some(if captare {
                        tr("While saving or uploading is expected to take a while: how far it is and the time left, with a loading bar or as text only")
                    } else {
                        tr("While saving or uploading is expected to take a while. The loading bar needs Captare's own style")
                    }),
                    self.choose("notif-progress", &[(ProgressNotification::Bar, tr("Loading Bar")), (ProgressNotification::Text, tr("Text Only")), (ProgressNotification::Off, tr("Off"))], &n.progress, G, |c, v| c.notifications.progress = v, t),
                    t,
                ))
                .group(progress_fold, false, |g| {
                    let shown = if n.progress_duration > 0.0 { format!("{:.0} s", n.progress_duration) } else { tr("Until Done").to_string() };
                    g.child(row(
                        tr("Progress Shown For"),
                        Some(tr("Seconds before it fades; it closes sooner when the work is done")),
                        self.step("notif-progress-dur", shown, 76.0, G, progress_longer, t, cx),
                        t,
                    ))
                })
                .when(cfg!(windows), |d| {
                    d.child(row(
                        tr("Quiet During Full Screen"),
                        Some(tr("No notifications while a game, video or presentation fills the screen (errors still show)")),
                        self.toggle("notif-quiet", n.quiet_when_fullscreen, G, |c| c.notifications.quiet_when_fullscreen = !c.notifications.quiet_when_fullscreen, t),
                        t,
                    ))
                })
                .child(block(tr("Show a Test Notification"), div().flex().pt_1().pb_2().child(test)))
            })
            .child(row(tr("Sounds"), Some(tr("Play a sound when a capture or upload finishes")), self.toggle("sounds", c.general.play_sounds, G, |c| c.general.play_sounds = !c.general.play_sounds, t), t))
            .group(sounds, false, |d| {
                d.child(row(tr("Capture Sound"), Some(tr("Its switch, Shutter Sound, is under Screenshot")), capture, t))
                    .child(row(tr("Finished"), Some(tr("When a capture or upload is done")), finished, t))
                    .child(row(tr("Action"), Some(tr("When a color was copied, a text or QR code read, or a custom action is done")), action, t))
                    .child(row(tr("Error"), None, failed, t))
            })]
    }

    /// A sound's own file with the buttons to choose it or go back to Captare's, and its switch.
    #[allow(clippy::type_complexity)]
    fn sound(&self, id: &'static str, file: &std::path::Path, on: Option<(bool, fn(&mut SoundSettings))>, of: fn(&mut SoundSettings) -> &mut std::path::PathBuf, t: &Theme) -> gpui::Div {
        use TaskGroup::Notifications as G;
        let own = !file.as_os_str().is_empty();
        let target = self.target.clone();
        let choose = button(ElementId::Name(format!("ts-sound-{id}").into()), tr("Choose…"), ButtonKind::Normal, t).on_click(move |_, _, cx| {
            let target = target.clone();
            cx.spawn(async move |cx| {
                let r = cx.background_spawn(async { crate::ui::dialogs::open_file_dialog(tr("Sound"), false, false, &[(tr("Sound"), captare_tools::sound::OWN_TYPES)]) }).await;
                cx.update(|cx| match r {
                    Ok(files) => {
                        if let Some(f) = files.into_iter().next() {
                            captare_tools::sound::play_own(captare_tools::sound::Sound::Action, f.clone());
                            target.edit(G, |c| *of(&mut c.general.sounds) = f, cx);
                        }
                    }
                    Err(e) => crate::pipeline::error(tr("File dialog failed"), &e, cx),
                });
            })
            .detach();
        });
        let target = self.target.clone();
        let name = if own { file.file_name().unwrap_or_default().to_string_lossy().into_owned() } else { tr("Captare's own").to_string() };
        div()
            .flex()
            .items_center()
            .gap_2()
            .child(div().max_w(px(180.0)).min_w_0().truncate().text_xs().text_color(t.text_muted).child(name))
            .when(own, |d| {
                d.child(icon_button("undo", tr("Captare's own"), t).id(ElementId::Name(format!("ts-sound-{id}-own").into())).on_click(move |_, _, cx| target.edit(G, |c| *of(&mut c.general.sounds) = Default::default(), cx)))
            })
            .child(choose)
            .children(on.map(|(on, flip)| self.toggle(&format!("sound-{id}-on"), on, G, move |c| flip(&mut c.general.sounds), t)))
    }

    fn image(&mut self, c: &Config, t: &Theme, window: &mut Window, cx: &mut Context<Self>) -> Vec<Rows> {
        use TaskGroup::Image as G;
        let o = &c.output;
        let large = fold("ts-img-large", o.large_image_threshold_kib > 0, window, cx);
        let jpeg = o.format == ImageFormat::Jpeg || (o.large_image_threshold_kib > 0 && o.large_image_format == ImageFormat::Jpeg);
        let limit = match o.large_image_threshold_kib {
            0 => tr("Off").to_string(),
            k if k % 1024 == 0 => format!("{} MB", k / 1024),
            k => format!("{k} KB"),
        };
        let size = |n: u32| if n == 0 { tr("Automatic").to_string() } else { format!("{n} px") };
        let mut cards = vec![card(Some(tr("Image File")), t)
            .child(row(
                tr("Format"),
                None,
                self.choose(
                    "img-fmt",
                    &[(ImageFormat::Png, "PNG"), (ImageFormat::Jpeg, "JPEG"), (ImageFormat::Webp, "WebP"), (ImageFormat::Bmp, "BMP"), (ImageFormat::Tiff, "TIFF"), (ImageFormat::Gif, "GIF")],
                    &o.format,
                    G,
                    |c, v| c.output.format = v,
                    t,
                ),
                t,
            ))
            .when(o.format == ImageFormat::Png, |d| {
                d.child(row(
                    tr("PNG Compression"),
                    Some(tr("Best makes smaller files but takes longer; the picture is the same")),
                    self.choose("img-png", &[(PngCompression::Fast, tr("Fast")), (PngCompression::Default, tr("Normal")), (PngCompression::Best, tr("Best"))], &o.png_compression, G, |c, v| c.output.png_compression = v, t),
                    t,
                ))
            })
            .when(jpeg, |d| {
                d.child(row(
                    tr("JPEG Quality"),
                    Some(tr("Higher is better and makes bigger files (1-100, 90 by default)")),
                    self.step("img-q", o.jpeg_quality.to_string(), 44.0, G, |c, dir, shift| c.output.jpeg_quality = stepped(c.output.jpeg_quality.into(), dir, if shift { 10 } else { 1 }, 1, 100) as u8, t, cx),
                    t,
                ))
            })
            .child(row(
                tr("Use Another Format for Large Images"),
                Some(tr("When the file would be bigger than this")),
                self.step("img-limit", limit, 64.0, G, |c, dir, shift| c.output.large_image_threshold_kib = stepped(c.output.large_image_threshold_kib, dir, if shift { 5120 } else { 512 }, 0, 102_400), t, cx),
                t,
            ))
            .group(large, false, |d| {
                d.child(row(
                    tr("Format for Large Images"),
                    None,
                    self.choose("img-large-fmt", &[(ImageFormat::Jpeg, "JPEG"), (ImageFormat::Webp, "WebP"), (ImageFormat::Png, "PNG")], &o.large_image_format, G, |c, v| c.output.large_image_format = v, t),
                    t,
                ))
            })
            .child(row(
                tr("Remove Private Metadata"),
                Some(tr("Save images without details such as place, camera and program")),
                self.toggle("img-meta", o.strip_metadata, G, |c| c.output.strip_metadata = !c.output.strip_metadata, t),
                t,
            ))];
        if self.defaults() {
            let width = self.step("thumb-w", size(o.thumbnail_width), 72.0, G, |c, dir, shift| c.output.thumbnail_width = thumb(c.output.thumbnail_width, c.output.thumbnail_height, dir, shift), t, cx);
            let height = self.step("thumb-h", size(o.thumbnail_height), 72.0, G, |c, dir, shift| c.output.thumbnail_height = thumb(c.output.thumbnail_height, c.output.thumbnail_width, dir, shift), t, cx);
            let suffix = self.text("thumb-suffix", o.thumbnail_suffix.clone(), "", G, |c, v| c.output.thumbnail_suffix = v, window, cx);
            cards.push(
                card(Some(tr("Thumbnails")), t)
                    .child(div().pb_1().child(muted(tr("Size of the small picture saved by the \"Save Thumbnail to File\" task."), t)))
                    .child(row(tr("Width"), None, width, t))
                    .child(row(tr("Height"), Some(tr("Automatic keeps the picture's shape")), height, t))
                    .child(row(tr("Added to the Name"), Some(tr("After the picture's own name")), div().w(px(160.0)).child(suffix), t))
                    .child(row(tr("Skip Small Pictures"), Some(tr("No thumbnail of a picture that is no bigger than one")), self.toggle("thumb-small", o.thumbnail_skip_small, G, |c| c.output.thumbnail_skip_small = !c.output.thumbnail_skip_small, t), t)),
            );
        }
        cards
    }

    fn effects(&mut self, c: &Config, t: &Theme, cx: &mut Context<Self>) -> Vec<Rows> {
        let preset = crate::ui::main_window::preset_in_use(c, &c.task).unwrap_or_else(|| tr("None").to_string());
        use TaskGroup::Effects as G;
        let k = &c.task;
        vec![card(Some(tr("Image Effects")), t)
            .when(!k.effects_random, |d| d.child(row(tr("Add Image Effects"), Some(tr("Effect preset used by the \"Add Image Effects\" task")), self.pick(Pick::Effects, preset, t, cx), t)))
            .child(row(tr("Random Preset"), Some(tr("Add Image Effects uses another of your presets each time")), self.toggle("fx-random", k.effects_random, G, |c| c.task.effects_random = !c.task.effects_random, t), t))
            .child(row(tr("Only for Areas"), Some(tr("Add Image Effects leaves captures of windows and screens as they are")), self.toggle("fx-region", k.effects_region_only, G, |c| c.task.effects_region_only = !c.task.effects_region_only, t), t))
            .child(row(tr("Show the Effects Window First"), Some(tr("To change the effects of each capture. Closing it adds none")), self.toggle("fx-window", k.effects_window, G, |c| c.task.effects_window = !c.task.effects_window, t), t))
            .when(self.defaults(), |d| d.child(row(tr("Beautify Image"), Some(tr("Effect preset used by the \"Beautify Image\" task")), self.pick(Pick::Beautify, c.beautify_preset.clone(), t, cx), t)))
            .child(row(
                tr("Effect Presets"),
                Some(tr("Create and change presets on the Image Effects page")),
                button("ts-fx-open", tr("Open"), ButtonKind::Normal, t).on_click(|_, _, cx| crate::ui::main_window::show(Some(crate::command::Page::Effects), cx)),
                t,
            ))]
    }

    fn screenshot(&mut self, c: &Config, t: &Theme, window: &mut Window, cx: &mut Context<Self>) -> Vec<Rows> {
        use TaskGroup::Capture as G;
        let k = &c.capture;
        let delay = c.task.capture_delay.round() as u32;
        let mut cards = vec![card(Some(tr("Screenshot")), t)
            .child(row(
                tr("Capture Delay"),
                Some(tr("Wait before capturing (for menus and tooltips)")),
                self.choose("delay", &[(0u32, tr("None")), (1, tr("1 s")), (3, tr("3 s")), (5, tr("5 s")), (10, tr("10 s"))], &delay, G, |c, v| c.task.capture_delay = v as f32, t),
                t,
            ))
            .child(row(tr("Show Mouse Cursor"), None, self.toggle("cursor", k.show_cursor, G, |c| c.capture.show_cursor = !c.capture.show_cursor, t), t))
            .child(row(tr("Window Decorations"), Some(tr("Include the title bar when capturing windows")), self.toggle("deco", k.window_decorations, G, |c| c.capture.window_decorations = !c.capture.window_decorations, t), t))
            .when(cfg!(windows), |d| {
                d.child(row(
                    tr("Transparent Windows"),
                    Some(tr("Window captures keep round corners and see-through parts, without what is behind the window. The window flickers for a moment")),
                    self.toggle("seethrough", k.window_transparent, G, |c| c.capture.window_transparent = !c.capture.window_transparent, t),
                    t,
                ))
            })
            .child(row(
                tr("Window Shadow"),
                Some(if cfg!(windows) { tr("Include the window's drop shadow, when Transparent Windows is on") } else { tr("Include the window's drop shadow in window captures (KDE Plasma)") }),
                self.toggle("shadow", k.window_shadow, G, |c| c.capture.window_shadow = !c.capture.window_shadow, t),
                t,
            ))
            .child(row(
                tr("Shutter Sound"),
                Some(tr("Play a camera sound after each capture (when Sounds is on)")),
                self.toggle("shutter", k.play_shutter_sound, G, |c| c.capture.play_shutter_sound = !c.capture.play_shutter_sound, t),
                t,
            ))
            .child(row(
                tr("Capture Animation"),
                Some(tr("Briefly flash what was captured (full screen, monitor and window captures)")),
                self.toggle("capture-anim", k.capture_animation, G, |c| c.capture.capture_animation = !c.capture.capture_animation, t),
                t,
            ))
            .child(row(
                tr("Resolution"),
                Some(tr("Pixels kept for each screen pixel. Screen keeps every pixel as it is; the larger sizes keep small captures sharp where they are shown big, in bigger files")),
                self.choose("res", &resolutions(), &k.resolution, G, |c, v| c.capture.resolution = v, t),
                t,
            ))
            .child(row(
                tr("Enlarge With"),
                Some(tr("Sharp keeps text and edges crisp; Smooth blends the pixels, for photos")),
                self.choose("res-filter", &resolution_filters(), &k.resolution_filter, G, |c, v| c.capture.resolution_filter = v, t),
                t,
            ))];
        // One of each, whatever hotkey is used.
        if self.defaults() {
            cards.push(self.custom_region(c, t, window, cx));
            cards.push(self.custom_window(c, t, window, cx));
            cards.push(self.auto_capture(c, t, cx));
        }
        cards
    }

    fn custom_region(&mut self, c: &Config, t: &Theme, window: &mut Window, cx: &mut Context<Self>) -> Rows {
        const KEY: &str = "custom-region";
        let now = c.capture.custom_region;
        // What was typed stays as typed while it means the same.
        let shown = self.drafts.get(KEY).filter(|d| region_of(d) == now).cloned().unwrap_or_else(|| now.map(|[x, y, w, h]| format!("{x}, {y}, {w}, {h}")).unwrap_or_default());
        let (edited, field) = edited_text_field(ElementId::Name("ts-custom-region".into()), &shown, "0, 0, 1280, 720".into(), window, cx);
        if let Some(typed) = edited {
            AppState::get_mut(cx).config.capture.custom_region = region_of(&typed);
            self.drafts.insert(KEY.to_string(), typed);
            crate::ui::main_window::save_soon(cx);
            notify_after_draw(cx);
        }
        let select = button("ts-custom-region-pick", tr("Select on Screen"), ButtonKind::Normal, t).on_click(cx.listener(|w, _, _, cx| {
            w.drafts.remove(KEY);
            crate::ui::tools::choose_custom_region(cx);
        }));
        card(Some(tr("Custom Region")), t).child(row(
            tr("Area"),
            Some(tr("Left, top, width and height. The Custom Region capture always takes this area; while it is empty, you select one each time")),
            div().flex().items_center().gap_2().w(px(440.0)).max_w_full().child(div().flex_1().min_w_0().child(field)).child(select),
            t,
        ))
    }

    /// The window "Capture Window by Title" takes; the same for every hotkey.
    fn custom_window(&mut self, c: &Config, t: &Theme, window: &mut Window, cx: &mut Context<Self>) -> Rows {
        let (edited, field) = edited_text_field("ts-custom-window".into(), &c.capture.custom_window, tr("Part of the title").into(), window, cx);
        if let Some(typed) = edited {
            AppState::get_mut(cx).config.capture.custom_window = typed;
            crate::ui::main_window::save_soon(cx);
            notify_after_draw(cx);
        }
        card(Some(tr("Window by Title")), t).child(row(
            tr("Title"),
            Some(tr("The Window by Title capture takes the topmost window with this in its title, or in its program's name")),
            div().w(px(280.0)).max_w_full().child(field),
            t,
        ))
    }

    fn auto_capture(&mut self, c: &Config, t: &Theme, cx: &mut Context<Self>) -> Rows {
        use TaskGroup::Capture as G;
        use captare_core::task::CaptureKind as K;
        let a = &c.auto_capture;
        let secs = a.interval_secs.round().max(1.0) as u32;
        let running = AppState::get(cx).auto_capture_running.load(std::sync::atomic::Ordering::SeqCst);
        let limit = if a.repeat_limit == 0 { tr("Never").to_string() } else { a.repeat_limit.to_string() };
        let start = button("ts-auto-start", if running { tr("Stop") } else { tr("Start") }, if running { ButtonKind::Primary } else { ButtonKind::Normal }, t)
            .on_click(move |_, _, cx| crate::ui::tools::set_auto_capture(Some(!running), None, cx));
        card(Some(tr("Auto Capture")), t)
            .child(row(tr("Capture Again and Again"), Some(tr("Changes to the settings below apply from the next start")), start, t))
            .child(row(
                tr("What to Capture"),
                None,
                self.choose(
                    "auto-kind",
                    &[(K::Fullscreen, tr("Fullscreen")), (K::ActiveMonitor, tr("Active Monitor")), (K::ActiveWindow, tr("Active Window")), (K::LastRegion, tr("Last Region")), (K::CustomRegion, tr("Custom Region"))],
                    &a.kind,
                    G,
                    |c, v| c.auto_capture.kind = v,
                    t,
                ),
                t,
            ))
            .child(row(
                tr("Time Between Captures"),
                None,
                self.step("auto-secs", interval_label(secs), 72.0, G, |c, dir, shift| c.auto_capture.interval_secs = next_interval(c.auto_capture.interval_secs.round().max(1.0) as u32, dir, shift) as f32, t, cx),
                t,
            ))
            .child(row(
                tr("Stop After"),
                Some(tr("The number of captures")),
                self.step("auto-limit", limit, 60.0, G, |c, dir, shift| c.auto_capture.repeat_limit = stepped(c.auto_capture.repeat_limit, dir, if shift { 10 } else { 1 }, 0, 100_000), t, cx),
                t,
            ))
            .child(row(
                tr("Wait for Uploads"),
                Some(tr("Take the next capture only when the earlier ones are saved and uploaded")),
                self.toggle("auto-wait", a.wait_for_uploads, G, |c| c.auto_capture.wait_for_uploads = !c.auto_capture.wait_for_uploads, t),
                t,
            ))
    }

    fn region(&mut self, r: &RegionSettings, t: &Theme, window: &mut Window, cx: &mut Context<Self>) -> Vec<Rows> {
        use TaskGroup::Region as G;
        let color = self.text("color-fmt", r.color_format.clone(), "$hex", G, |c, v| c.region.color_format = v, window, cx);
        let magnifier = fold("ts-mag", r.show_magnifier, window, cx);
        let mut sizes: Vec<[u32; 2]> = SNAP_PRESETS.to_vec();
        sizes.extend(r.snap_sizes.iter().filter(|s| !SNAP_PRESETS.contains(s)).copied());
        let chips = div().flex().flex_wrap().gap_1().max_w(px(440.0)).children(sizes.into_iter().map(|size| {
            let target = self.target.clone();
            let kind = if r.snap_sizes.contains(&size) { ButtonKind::Primary } else { ButtonKind::Normal };
            let label = format!("{}×{}", size[0], size[1]);
            button(ElementId::Name(format!("ts-snap-{label}").into()), label, kind, t).on_click(move |_, _, cx| target.edit(G, |c| flip(&mut c.region.snap_sizes, size), cx))
        }));
        let codes = div().flex().flex_wrap().gap_1().pb_2().children([("$hex", "#hex"), ("$r, $g, $b", "r, g, b"), ("rgb($r, $g, $b)", "rgb()"), ("$decimal", tr("Decimal"))].map(|(f, l)| {
            let target = self.target.clone();
            button(ElementId::Name(format!("ts-color-{f}").into()), l, ButtonKind::Ghost, t).on_click(move |_, _, cx| target.edit(G, |c| c.region.color_format = f.to_string(), cx))
        }));
        // In steps of 5 %; never so dark that nothing can be made out.
        let dim = (r.dim_opacity * 100.0).round() as i64;
        let dimmer = |c: &mut Config, dir: i64, _: bool| c.region.dim_opacity = ((c.region.dim_opacity * 20.0).round() as i64 + dir).clamp(0, 18) as f32 / 20.0;
        vec![
            card(Some(tr("Region Selection")), t)
                .child(row(tr("Snap Selection to Windows"), None, self.toggle("snap", r.snap_to_windows, G, |c| c.region.snap_to_windows = !c.region.snap_to_windows, t), t))
                .when(cfg!(windows), |d| {
                    d.child(row(
                        tr("Snap Inside Windows"),
                        Some(tr("Panels are parts Windows knows itself. Buttons asks each program under the mouse for its buttons and lists; browsers can take a moment and use more memory afterwards")),
                        self.choose("snapin", &[(SnapInside::Nothing, tr("Off")), (SnapInside::Panels, tr("Panels")), (SnapInside::Controls, tr("Panels and Buttons"))], &r.snap_inside, G, |c, v| c.region.snap_inside = v, t),
                        t,
                    ))
                })
                .child(row(
                    tr("Only the Monitor With the Mouse"),
                    Some(tr("The other monitors stay as they are while you select")),
                    self.toggle("onemon", r.one_monitor, G, |c| c.region.one_monitor = !c.region.one_monitor, t),
                    t,
                ))
                .child(row(
                    tr("Capture on Mouse Release"),
                    Some(tr("Only when the annotation toolbar and the quick action toolbar are off")),
                    self.toggle("release", r.confirm_on_release, G, |c| c.region.confirm_on_release = !c.region.confirm_on_release, t),
                    t,
                ))
                .child(row(tr("Annotation Toolbar"), Some(tr("Show drawing tools while selecting a region")), self.toggle("annot", r.annotation_toolbar, G, |c| c.region.annotation_toolbar = !c.region.annotation_toolbar, t), t))
                .child(row(tr("Quick Action Toolbar"), Some(tr("Show copy / save / upload / annotate buttons under the selection")), self.toggle("quick", r.quick_annotate, G, |c| c.region.quick_annotate = !c.region.quick_annotate, t), t))
                .child(row(tr("Multiple Regions"), Some(tr("Hold Ctrl to add regions; they are combined")), self.toggle("multi", r.multi_region, G, |c| c.region.multi_region = !c.region.multi_region, t), t))
                .child(row(tr("Preset Sizes"), Some(tr("Hold Alt while selecting a region to snap to the nearest of these sizes (in pixels)")), chips, t))
                .child(row(tr("Dim the Screen"), Some(tr("How dark the area outside the selection gets")), self.step("dim", format!("{dim} %"), 52.0, G, dimmer, t, cx), t))
                .child(row(tr("Dim Outside Selection Only"), Some(tr("Turn off to clear dimming once a selection box is active")), self.toggle("dimsel", r.dim_all_except_selection, G, |c| c.region.dim_all_except_selection = !c.region.dim_all_except_selection, t), t))
                .child(row(tr("Crosshair"), None, self.toggle("cross", r.show_crosshair, G, |c| c.region.show_crosshair = !c.region.show_crosshair, t), t))
                .child(row(tr("Center Crosshair"), None, self.toggle("crossc", r.show_center_crosshair, G, |c| c.region.show_center_crosshair = !c.region.show_center_crosshair, t), t))
                .child(row(tr("Screen Crosshair"), None, self.toggle("crosss", r.show_screen_crosshair, G, |c| c.region.show_screen_crosshair = !c.region.show_screen_crosshair, t), t))
                .child(row(tr("Custom Info Text"), Some(tr("Template: $x, $y, $r, $g, $b, $hex, $HEX, $n")), self.toggle("cinfo-on", r.use_custom_info_text, G, |c| c.region.use_custom_info_text = !c.region.use_custom_info_text, t), t))
                .when(r.use_custom_info_text, |d| {
                    d.child(row(tr("Info Text Format"), None, self.text("cinfo-fmt", r.custom_info_text.clone(), "$x, $y  $HEX", G, |c, v| c.region.custom_info_text = v, window, cx), t))
                })
                .child(row(tr("Selection Info"), None, self.toggle("info", r.show_info, G, |c| c.region.show_info = !c.region.show_info, t), t)),
            card(Some(tr("Mouse Buttons")), t)
                .child(row(tr("Right Button"), None, self.pick(Pick::RegionClick(0), region_click(r.right_click), t, cx), t))
                .child(row(tr("Middle Button"), None, self.pick(Pick::RegionClick(1), region_click(r.middle_click), t, cx), t))
                .child(row(tr("Back Button"), None, self.pick(Pick::RegionClick(2), region_click(r.back_click), t, cx), t))
                .child(row(tr("Forward Button"), None, self.pick(Pick::RegionClick(3), region_click(r.forward_click), t, cx), t)),
            card(Some(tr("Magnifier")), t)
                .child(row(tr("Magnifier in Region Selection"), None, self.toggle("mag", r.show_magnifier, G, |c| c.region.show_magnifier = !c.region.show_magnifier, t), t))
                .group(magnifier, false, |g| {
                    g.child(row(
                        tr("Magnifier Shape"),
                        None,
                        self.choose("magshape", &[(MagnifierShape::Square, tr("Square")), (MagnifierShape::Circle, tr("Circle"))], &r.magnifier_shape, G, |c, v| c.region.magnifier_shape = v, t),
                        t,
                    ))
                    .child(row(
                        tr("Magnifier Grid"),
                        Some(tr("Thin lines between the magnified pixels, as in ShareX. Off: the pixels touch, as on the outer edge of the round magnifier")),
                        self.toggle("maggrid", r.magnifier_grid, G, |c| c.region.magnifier_grid = !c.region.magnifier_grid, t),
                        t,
                    ))
                    .child(row(
                        tr("Magnifier Zoom"),
                        None,
                        self.choose("magzoom", &[(6u32, "6×"), (8, "8×"), (10, "10×"), (14, "14×"), (20, "20×")], &r.magnifier_zoom, G, |c, v| c.region.magnifier_zoom = v, t),
                        t,
                    ))
                    .child(row(
                        tr("Magnifier Size"),
                        Some(tr("0 sizes automatically from pixels × zoom")),
                        self.step("magsize", if r.magnifier_size == 0 { tr("Auto").into() } else { format!("{} px", r.magnifier_size) }, 60.0, G, |c, dir, shift| c.region.magnifier_size = stepped(c.region.magnifier_size, dir, if shift { 50 } else { 10 }, 0, 500), t, cx),
                        t,
                    ))
                    .child(row(
                        tr("Magnifier Scroll Action"),
                        Some(tr("Hold Ctrl to flip between Zoom and Resize")),
                        self.choose("magscroll", &[(captare_core::config::MagnifierScroll::Zoom, tr("Zoom")), (captare_core::config::MagnifierScroll::Resize, tr("Resize"))], &r.magnifier_scroll, G, |c, v| c.region.magnifier_scroll = v, t),
                        t,
                    ))
                }),
            card(Some(tr("Screen Color Picker")), t)
                .child(row(tr("Copy Format"), Some("$hex $HEX $r $g $b $a $h $s $v $c $m $y $k $decimal"), div().w(px(240.0)).max_w_full().child(color), t))
                .child(codes),
        ]
    }

    fn recording(&mut self, c: &Config, t: &Theme, window: &mut Window, cx: &mut Context<Self>) -> Vec<Rows> {
        use TaskGroup::Recording as G;
        let r = &c.recording;
        let dir = Folder {
            key: "rec-dir",
            title: tr("Save Recordings To"),
            current: r.output_dir.display().to_string(),
            placeholder: "~/Videos/Captare",
            group: G,
            set: |c, d| c.recording.output_dir = d,
            default: captare_core::paths::default_recordings_dir,
        };
        let dir = self.folder(dir, t, window, cx);
        let off = |n: u32, s: String| if n == 0 { tr("Off").to_string() } else { s };
        // Which devices, and how loud.
        let named = |d: &captare_core::config::Device, default: &'static str| if d.id.is_empty() { default.to_string() } else { d.name.clone() };
        let volume = |v: u32, dir: i64, shift: bool| stepped(v, dir, if shift { 25 } else { 5 }, 0, 400);
        let sound = card(Some(tr("Sound Devices")), t)
            .child(row(tr("Output Device"), Some(tr("System audio is what this device plays")), self.pick(Pick::Speaker, named(&r.speaker_device, tr("Default Output")), t, cx), t))
            .child(row(
                tr("System Volume"),
                None,
                self.step("rsysvol", format!("{} %", r.system_volume), 52.0, G, move |c, dir, shift| c.recording.system_volume = volume(c.recording.system_volume, dir, shift), t, cx),
                t,
            ))
            .child(row(tr("Microphone Device"), None, self.pick(Pick::Microphone, named(&r.microphone_device, tr("Default Microphone")), t, cx), t))
            .child(row(
                tr("Microphone Volume"),
                None,
                self.step("rmicvol", format!("{} %", r.microphone_volume), 52.0, G, move |c, dir, shift| c.recording.microphone_volume = volume(c.recording.microphone_volume, dir, shift), t, cx),
                t,
            ));
        let blocked = c.general.block_webcam;
        let shown = r.webcam.show && !blocked;
        let details = fold("ts-webcam", shown, window, cx);
        let w = &r.webcam;
        let corners = [(Corner::TopLeft, tr("Top Left")), (Corner::TopRight, tr("Top Right")), (Corner::BottomLeft, tr("Bottom Left")), (Corner::BottomRight, tr("Bottom Right"))];
        let webcam = card(Some(tr("Webcam")), t)
            .child(row(
                tr("Show the Webcam"),
                Some(if blocked { tr("Blocked: Settings > Uploads & Privacy > Block the Webcam is on") } else { tr("In a small window over what is recorded; drag it where you want it") }),
                self.toggle("cam", shown, G, move |c| {
                    if !blocked {
                        c.recording.webcam.show = !c.recording.webcam.show;
                    }
                }, t)
                .when(blocked, |d| d.opacity(0.4)),
                t,
            ))
            .group(details, false, |g| {
                g.child(row(tr("Webcam"), None, self.pick(Pick::Camera, named(&w.device, tr("First Webcam Found")), t, cx), t))
                    .child(row(tr("Size"), None, self.step("camsize", format!("{} px", w.size), 60.0, G, |c, dir, shift| c.recording.webcam.size = stepped(c.recording.webcam.size, dir, if shift { 100 } else { 20 }, 80, 800), t, cx), t))
                    .child(row(tr("Width (%)"), Some(tr("0 uses fixed Size above")), self.step("campct", if w.width_percent == 0 { tr("Off").into() } else { format!("{} %", w.width_percent) }, 56.0, G, |c, dir, shift| c.recording.webcam.width_percent = stepped(c.recording.webcam.width_percent, dir, if shift { 10 } else { 1 }, 0, 50), t, cx), t))
                    .child(row(tr("Margin"), None, self.step("cammargin", format!("{} px", w.margin), 56.0, G, |c, dir, shift| c.recording.webcam.margin = stepped(c.recording.webcam.margin, dir, if shift { 16 } else { 4 }, 0, 200), t, cx), t))
                    .child(row(tr("Frame Rate"), Some(tr("0 uses the camera default")), self.step("camfps", if w.fps == 0 { tr("Auto").into() } else { format!("{} fps", w.fps) }, 60.0, G, |c, dir, shift| c.recording.webcam.fps = stepped(c.recording.webcam.fps, dir, if shift { 10 } else { 5 }, 0, 60), t, cx), t))
                    .child(row(tr("Corner"), None, self.choose("camcorner", &corners, &w.corner, G, |c, v| c.recording.webcam.corner = v, t), t))
                    .child(row(tr("Shape"), None, self.choose("camshape", &[(true, tr("Round")), (false, tr("Rectangle"))], &w.round, G, |c, v| c.recording.webcam.round = v, t), t))
            });
        let limit = |c: &mut Config, dir: i64, shift: bool| c.recording.max_duration = stepped(c.recording.max_duration, dir, if shift { 60 } else { 5 }, 0, 6 * 3600);
        vec![
            card(Some(tr("Screen Recording")), t)
                .child(row(tr("Show Cursor"), None, self.toggle("rcursor", r.show_cursor, G, |c| c.recording.show_cursor = !c.recording.show_cursor, t), t))
                .child(row(
                    tr("Countdown"),
                    Some(tr("Seconds before recording starts; the bar can cancel it")),
                    self.step("rcount", off(r.countdown, format!("{} s", r.countdown)), 44.0, G, |c, dir, _| c.recording.countdown = stepped(c.recording.countdown, dir, 1, 0, 30), t, cx),
                    t,
                ))
                .child(row(
                    tr("Time Limit"),
                    Some(tr("Stop and save after this long; the bar counts down")),
                    self.step("rlimit", off(r.max_duration, format!("{}:{:02}", r.max_duration / 60, r.max_duration % 60)), 52.0, G, limit, t, cx),
                    t,
                ))
                .child(row(
                    tr("Ask Before Discarding"),
                    Some(tr("Discarding or restarting a recording asks on the bar first")),
                    self.toggle("rconfirm", r.confirm_discard, G, |c| c.recording.confirm_discard = !c.recording.confirm_discard, t),
                    t,
                ))
                .child(row(
                    tr("Pre-Recording Controls"),
                    Some(tr("After selecting a region, show a toolbar to adjust camera, audio, cursor, and click highlights before recording starts")),
                    self.toggle("rpre", r.pre_record, G, |c| c.recording.pre_record = !c.recording.pre_record, t),
                    t,
                ))
                .child(row(
                    tr("Recording Border"),
                    Some(tr("How the outline around the recorded area is drawn while recording")),
                    self.choose(
                        "rbstyle",
                        &[(RecordingBorderStyle::Dotted, tr("Dotted")), (RecordingBorderStyle::Solid, tr("Solid"))],
                        &r.border_style,
                        G,
                        |c, v| c.recording.border_style = v,
                        t,
                    ),
                    t,
                ))
                .when(cfg!(windows), |d| {
                    d.child(row(
                        tr("Follow a Moving Window"),
                        Some(tr("A recorded window stays in the video when you move it. Takes a little more work than recording a fixed area")),
                        self.toggle("rfollow", r.follow_window, G, |c| c.recording.follow_window = !c.recording.follow_window, t),
                        t,
                    ))
                })
                .child(row(tr("Save Recordings To"), None, dir, t))
                .child(row(
                    tr("Resolution"),
                    Some(tr("Pixels videos and animations keep for each screen pixel. The larger sizes keep small recordings sharp where they are shown big, in bigger files and with more work while recording")),
                    self.choose("rres", &resolutions(), &r.resolution, G, |c, v| c.recording.resolution = v, t),
                    t,
                ))
                .child(row(
                    tr("Enlarge With"),
                    Some(tr("Sharp keeps text and edges crisp; Smooth blends the pixels, for photos")),
                    self.choose("rres-filter", &resolution_filters(), &r.resolution_filter, G, |c, v| c.recording.resolution_filter = v, t),
                    t,
                )),
            card(Some(tr("Video")), t)
                .child(row(tr("Video Format"), None, self.choose("vf", &[(VideoFormat::Mp4, "MP4"), (VideoFormat::Webm, "WebM"), (VideoFormat::Mkv, "MKV")], &r.format, G, |c, v| c.recording.format = v, t), t))
                .child(row(
                    tr("Video Codec"),
                    Some(tr("H.265 makes smaller files; some players and sites cannot play it")),
                    self.choose("codec", &[(VideoCodec::H264, "H.264"), (VideoCodec::Hevc, "H.265")], &r.codec, G, |c, v| c.recording.codec = v, t),
                    t,
                ))
                .child(row(tr("Encoder"), None, self.choose("enc", &encoders(), &r.encoder, G, |c, v| c.recording.encoder = v, t), t))
                .child(row(
                    tr("Quality"),
                    Some(tr("Lower is better and makes bigger files (0-51, 23 by default)")),
                    self.step("rq", r.quality.to_string(), 36.0, G, |c, dir, shift| c.recording.quality = stepped(c.recording.quality, dir, if shift { 5 } else { 1 }, 0, 51), t, cx),
                    t,
                ))
                .child(row(
                    tr("Frame Rate"),
                    Some(tr("Frames per second. Above your screen's refresh rate, frames repeat and files grow")),
                    self.pick(Pick::Fps(false), frame_rate_label(r.fps, r.fps_monitor), t, cx),
                    t,
                ))
                .child(row(
                    tr("System Audio"),
                    Some(tr("Videos only: GIF, WebP and APNG have no sound")),
                    self.toggle("sysaudio", r.system_audio(), G, |c| c.recording.set_sources(!c.recording.system_audio(), c.recording.microphone()), t),
                    t,
                ))
                .child(row(
                    tr("Microphone"),
                    Some(tr("Videos only: GIF, WebP and APNG have no sound")),
                    self.toggle("mic", r.microphone(), G, |c| c.recording.set_sources(c.recording.system_audio(), !c.recording.microphone()), t),
                    t,
                )),
            sound,
            webcam,
            card(Some(tr("Animations")), t)
                .child(row(tr("Animated Format"), None, self.choose("gf", &[(VideoFormat::Gif, "GIF"), (VideoFormat::Webp, "WebP"), (VideoFormat::Apng, "APNG")], &r.gif_format, G, |c, v| c.recording.gif_format = v, t), t))
                .child(row(
                    tr("Animated Frame Rate"),
                    // GIF counts time in hundredths of a second, and players slow down faster ones.
                    Some(if r.gif_format == VideoFormat::Gif && (r.gif_fps > GIF_MAX_FPS || r.gif_fps_monitor) {
                        tr("GIF plays at most 50 frames per second: this one is made at 50. WebP and APNG have every rate")
                    } else {
                        tr("GIF plays at most 50 frames per second; WebP and APNG have every rate")
                    }),
                    self.pick(Pick::Fps(true), frame_rate_label(r.gif_fps, r.gif_fps_monitor), t, cx),
                    t,
                )),
        ]
    }

    fn scrolling(&mut self, c: &Config, t: &Theme, window: &mut Window, cx: &mut Context<Self>) -> Vec<Rows> {
        use TaskGroup::Scrolling as G;
        let s = &c.scrolling;
        let can = captare_capture::can_auto_scroll();
        let auto = fold("ts-scroll", s.auto_scroll && can, window, cx);
        vec![card(Some(tr("Scrolling Capture")), t)
            .child(row(
                tr("Scroll Automatically"),
                Some(if can { tr("Captare scrolls the area; off: you scroll it and the capture follows") } else { tr("Not available on this system: you scroll the area and the capture follows") }),
                self.toggle("sc-auto", s.auto_scroll, G, |c| c.scrolling.auto_scroll = !c.scrolling.auto_scroll, t),
                t,
            ))
            .group(auto, false, |g| {
                g.child(row(tr("Start at the Top"), None, self.toggle("sc-top", s.scroll_to_top, G, |c| c.scrolling.scroll_to_top = !c.scrolling.scroll_to_top, t), t))
                    .child(row(
                        tr("Scroll Amount"),
                        Some(tr("Mouse wheel steps between frames")),
                        self.step("sc-amount", s.scroll_amount.to_string(), 36.0, G, |c, dir, _| c.scrolling.scroll_amount = stepped(c.scrolling.scroll_amount, dir, 1, 1, 20), t, cx),
                        t,
                    ))
                    .child(row(
                        tr("Wait Between Frames"),
                        Some(tr("Give slow pages longer to settle")),
                        self.step("sc-delay", format!("{} ms", s.scroll_delay_ms), 64.0, G, |c, dir, shift| c.scrolling.scroll_delay_ms = stepped(c.scrolling.scroll_delay_ms, dir, if shift { 500 } else { 50 }, 50, 5000), t, cx),
                        t,
                    ))
                    .child(row(
                        tr("Scroll With"),
                        Some(tr("For windows the mouse wheel doesn't move. Keys go to the window, which becomes the active one")),
                        self.choose(
                            "sc-with",
                            &[(ScrollWith::Wheel, tr("Mouse Wheel")), (ScrollWith::ScrollBar, tr("Scroll Bar")), (ScrollWith::ArrowDown, tr("Arrow Keys")), (ScrollWith::PageDown, tr("Page Down"))],
                            &s.scroll_with,
                            G,
                            |c, v| c.scrolling.scroll_with = v,
                            t,
                        ),
                        t,
                    ))
                    .when(s.scroll_with == ScrollWith::Wheel, |g| g.child(row(
                        tr("Use the Real Mouse Wheel"),
                        Some(tr("For programs that ignore scrolling from outside; the pointer moves over the area while it runs")),
                        self.toggle("sc-real", s.real_wheel, G, |c| c.scrolling.real_wheel = !c.scrolling.real_wheel, t),
                        t,
                    )))
            })
            .child(row(
                tr("Most Frames"),
                None,
                self.step("sc-max", s.max_frames.to_string(), 44.0, G, |c, dir, shift| c.scrolling.max_frames = stepped(c.scrolling.max_frames, dir, if shift { 10 } else { 1 }, 2, 500), t, cx),
                t,
            ))
            .child(row(tr("Show the Result First"), Some(tr("Check the stitched image before the after-capture tasks")), self.toggle("sc-show", s.show_result, G, |c| c.scrolling.show_result = !c.scrolling.show_result, t), t))]
    }

    fn pin(&mut self, c: &Config, t: &Theme, cx: &mut Context<Self>) -> Vec<Rows> {
        // Shown for the defaults only, where the group has no meaning.
        use TaskGroup::Image as G;
        let p = &c.pin;
        let places = [
            (None, tr("Middle")),
            (Some(Corner::TopLeft), tr("Top Left")),
            (Some(Corner::TopRight), tr("Top Right")),
            (Some(Corner::BottomLeft), tr("Bottom Left")),
            (Some(Corner::BottomRight), tr("Bottom Right")),
        ];
        vec![card(Some(tr("Pin to Screen")), t)
            .child(row(
                tr("Size"),
                Some(tr("When it opens; the mouse wheel changes it. Pictures larger than the screen are made smaller")),
                self.step("pin-scale", format!("{} %", p.scale), 64.0, G, |c, dir, shift| c.pin.scale = stepped(c.pin.scale, dir, if shift { 50 } else { 10 }, 10, 800), t, cx),
                t,
            ))
            .child(row(
                tr("Opacity"),
                Some(tr("When it opens; Ctrl and the mouse wheel change it")),
                self.step("pin-opacity", format!("{} %", p.opacity), 64.0, G, |c, dir, shift| c.pin.opacity = stepped(c.pin.opacity, dir, if shift { 20 } else { 5 }, 15, 100), t, cx),
                t,
            ))
            .child(row(tr("Opens In"), cfg!(target_os = "linux").then(|| tr("On Wayland the desktop decides")), self.choose("pin-corner", &places, &p.corner, G, |c, v| c.pin.corner = v, t), t))
            .child(row(tr("Zoom Step"), Some(tr("Percent change per mouse wheel step")), self.step("pin-zstep", format!("{} %", p.scale_step), 64.0, G, |c, dir, _| c.pin.scale_step = stepped(c.pin.scale_step, dir, 1, 1, 100), t, cx), t))
            .child(row(tr("Opacity Step"), Some(tr("Percent change per Ctrl+wheel step")), self.step("pin-ostep", format!("{} %", p.opacity_step), 64.0, G, |c, dir, _| c.pin.opacity_step = stepped(c.pin.opacity_step, dir, 1, 1, 50), t, cx), t))
            .child(row(tr("High-Quality Scaling"), None, self.toggle("pin-hq", p.high_quality_scale, G, |c| c.pin.high_quality_scale = !c.pin.high_quality_scale, t), t))
            .child(row(tr("Border"), None, self.step("pin-border", format!("{} px", p.border), 64.0, G, |c, dir, _| c.pin.border = stepped(c.pin.border, dir, 1, 0, 20), t, cx), t))
            .child(row(tr("Shadow"), None, self.toggle("pin-shadow", p.shadow, G, |c| c.pin.shadow = !c.pin.shadow, t), t))]
    }

    fn ocr(&mut self, c: &Config, t: &Theme, window: &mut Window, cx: &mut Context<Self>) -> Vec<Rows> {
        use TaskGroup::Ocr as G;
        let o = &c.ocr;
        let installed = windows_ocr_languages();
        let mut d = card(Some(tr("Text Recognition")), t);
        if !installed.is_empty() {
            d = d.child(row(
                tr("Recognizer"),
                Some(tr("Windows OCR is built in; Tesseract must be installed and knows more languages")),
                self.choose("ocr-engine", &[(OcrEngine::Auto, tr("Automatic")), (OcrEngine::Windows, tr("Windows")), (OcrEngine::Tesseract, "Tesseract")], &o.engine, G, |c, v| c.ocr.engine = v, t),
                t,
            ));
            if captare_tools::ocr::resolve(o.engine) == OcrEngine::Windows {
                // The names live as long as the cached list, so they can label the buttons.
                let mut opts: Vec<(String, &'static str)> = vec![(String::new(), tr("My Languages"))];
                opts.extend(installed.iter().take(7).map(|(k, v)| (k.clone(), v.as_str())));
                d = d.child(row(
                    tr("Language"),
                    Some(tr("My Languages: those of your Windows profile. More: Settings > Time & language > Language & region")),
                    self.choose("ocr-win-lang", &opts, &o.windows_language, G, |c, v| c.ocr.windows_language = v, t),
                    t,
                ));
            }
        }
        if captare_tools::ocr::resolve(o.engine) == OcrEngine::Tesseract {
            let langs = self.text("ocr-langs", o.languages.clone(), "eng", G, |c, v| c.ocr.languages = v, window, cx);
            d = d.child(row(
                tr("OCR Languages"),
                Some(if !tesseract_installed() {
                    tr("Tesseract is not installed")
                } else if captare_tools::ocr::valid_languages(&o.languages) {
                    tr("Tesseract language codes joined with +, e.g. eng+deu")
                } else {
                    tr("Invalid: use lowercase codes joined with +, e.g. eng+deu")
                }),
                div().w(px(300.0)).max_w_full().child(langs),
                t,
            ));
        }
        vec![d
            .child(row(tr("Copy Text to Clipboard"), None, self.toggle("ocr-copy", o.copy_to_clipboard, G, |c| c.ocr.copy_to_clipboard = !c.ocr.copy_to_clipboard, t), t))
            .child(row(tr("Show Result Window"), Some(tr("Shows the text to review, copy or search")), self.toggle("ocr-window", o.show_result_window, G, |c| c.ocr.show_result_window = !c.ocr.show_result_window, t), t))
            .child(row(tr("Single Line"), Some(tr("Read the selection as one line of text")), self.toggle("ocr-single", o.single_line, G, |c| c.ocr.single_line = !c.ocr.single_line, t), t))]
    }

    fn uploads(&mut self, c: &Config, t: &Theme, window: &mut Window, cx: &mut Context<Self>) -> Vec<Rows> {
        use TaskGroup::Upload as G;
        let u = &c.upload;
        let mut cards = vec![card(Some(tr("Uploads")), t)
            .child(row(tr("Random File Names"), Some(tr("Do not reveal local file names to hosts")), self.toggle("rnd", u.random_file_name, G, |c| c.upload.random_file_name = !c.upload.random_file_name, t), t))
            .child(row(tr("Shorten Copied Links"), Some(tr("Uploading a URL from the clipboard shortens it")), self.toggle("shorten", u.shorten_clipboard_urls, G, |c| c.upload.shorten_clipboard_urls = !c.upload.shorten_clipboard_urls, t), t))
            .child(row(
                tr("Upload Clipboard Text as File"),
                Some(tr("Send copied text to the file destination as a .txt file instead of the text destination")),
                self.toggle("text-file", u.clipboard_text_as_file, G, |c| c.upload.clipboard_text_as_file = !c.upload.clipboard_text_as_file, t),
                t,
            ))
            .child(row(
                tr("After Capture Tasks for Picture Files"),
                Some(tr("Run the tasks of a screenshot (effects, actions, copying…) on pictures uploaded as files: chosen, dropped, from the browser or a watch folder. The original stays as it is")),
                self.toggle("tasks-files", u.tasks_for_files, G, |c| c.upload.tasks_for_files = !c.upload.tasks_for_files, t),
                t,
            ))
            .child(row(
                tr("After Capture Tasks for Copied Pictures"),
                Some(tr("The same for a picture uploaded from the clipboard; off, it is saved and uploaded")),
                self.toggle("tasks-clip", u.tasks_for_clipboard, G, |c| c.upload.tasks_for_clipboard = !c.upload.tasks_for_clipboard, t),
                t,
            ))];
        // For all hotkeys.
        if self.defaults() {
            cards.push(card(None, t).child(row(
                tr("Name Uploaded Files by the Pattern"),
                Some(tr("Files you upload get a name like captures do, from the File Naming page, instead of their own. Only while Random File Names is off")),
                self.toggle("up-pattern", u.name_files_by_pattern, G, |c| c.upload.name_files_by_pattern = !c.upload.name_files_by_pattern, t),
                t,
            )));
            let kind = self.text("text-ext", u.text_extension.clone(), "txt", G, |c, v| c.upload.text_extension = v, window, cx);
            let wrapper = self.text("text-wrap", u.text_wrapper.clone(), "<pre>%input</pre>", G, |c, v| c.upload.text_wrapper = v, window, cx);
            let lost = !u.text_wrapper.trim().is_empty() && !u.text_wrapper.contains("%input");
            cards.push(
                card(Some(tr("Clipboard")), t)
                    .child(row(
                        tr("Upload the File Behind a Link"),
                        Some(tr("Uploading a link to a file, such as a picture, from the clipboard downloads the file and uploads it")),
                        self.toggle("clip-links", u.clipboard_links_as_files, G, |c| c.upload.clipboard_links_as_files = !c.upload.clipboard_links_as_files, t),
                        t,
                    ))
                    .child(row(
                        tr("Share Copied Links"),
                        Some(tr("Uploading any other link from the clipboard sends it to the sharing service chosen under Destinations")),
                        self.toggle("clip-share", u.clipboard_share_links, G, |c| c.upload.clipboard_share_links = !c.upload.clipboard_share_links, t),
                        t,
                    ))
                    .child(row(
                        tr("Upload a List of a Copied Folder Path"),
                        Some(tr("When the clipboard has the path of a folder as text: the names of what is in it, made as set in the Directory Indexer")),
                        self.toggle("clip-index", u.clipboard_index_folders, G, |c| c.upload.clipboard_index_folders = !c.upload.clipboard_index_folders, t),
                        t,
                    ))
                    .child(row(
                        tr("Empty the Clipboard When an Upload Starts"),
                        Some(tr("So that an old link isn't pasted before the new one is there")),
                        self.toggle("clip-clear", u.clear_clipboard, G, |c| c.upload.clear_clipboard = !c.upload.clear_clipboard, t),
                        t,
                    )),
            );
            cards.push(
                card(Some(tr("Text")), t)
                    .child(row(tr("File Type"), Some(tr("The ending of uploaded text, such as txt or md")), div().w(px(110.0)).child(kind), t))
                    .child(row(tr("Put Text Into"), Some(tr("%input is the text. Leave empty to upload it as it is")), div().w(px(300.0)).max_w_full().child(wrapper), t))
                    .when(lost, |d| d.child(div().pb_2().text_xs().text_color(t.warning).child(tr("Not used: there is no %input in it"))))
                    .child(row(
                        tr("Write the Text for HTML"),
                        Some(tr("So that < and & in it show as they are")),
                        self.toggle("text-html", u.text_wrapper_html, G, |c| c.upload.text_wrapper_html = !c.upload.text_wrapper_html, t),
                        t,
                    )),
            );
            cards.push(card(Some(tr("After Upload Window")), t).child(row(
                tr("Close by Itself"),
                Some(tr("Not while the pointer is on it")),
                self.choose("up-close", &[(0u32, tr("Never")), (10, tr("10 s")), (30, tr("30 s")), (60, tr("1 min"))], &u.close_window_after, G, |c, v| c.upload.close_window_after = v, t),
                t,
            )));
        }
        cards
    }
}

fn text_type_label(k: captare_core::config::TextFileType) -> &'static str {
    use captare_core::config::TextFileType as T;
    match k {
        T::Txt => "TXT",
        T::Rtf => "RTF",
        T::Csv => "CSV",
        T::Md => "MD",
        T::Docx => "DOCX",
    }
}

fn link_type_label(k: captare_core::config::LinkFileType) -> &'static str {
    use captare_core::config::LinkFileType as L;
    match k {
        L::Url => "URL",
        L::Webloc => "WEBLOC",
        L::Desktop => "DESKTOP",
        L::Html => "HTML",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folder_presets_round_trip_and_custom_is_kept() {
        for l in [FolderLayout::Month, FolderLayout::Week, FolderLayout::Year] {
            assert_eq!(FolderLayout::detect(&l.template().unwrap()), l);
        }
        assert_eq!(FolderLayout::detect("%y-%mo/Woche %wy"), FolderLayout::Week);
        assert_eq!(FolderLayout::detect("%y/%mo/%d"), FolderLayout::Custom);
        assert_eq!(FolderLayout::detect(""), FolderLayout::Custom);
    }

    #[test]
    fn a_custom_region_is_read_as_typed() {
        assert_eq!(region_of("0, 0, 1280, 720"), Some([0, 0, 1280, 720]));
        assert_eq!(region_of("-1920 40 800x600"), Some([-1920, 40, 800, 600]));
        // Unfinished, without a size, or not numbers: none, so nothing wrong is captured.
        for s in ["", "0, 0, 1280", "0, 0, 0, 720", "0, 0, 10, -5", "1, 2, 3, 4, 5", "a, b, c, d", "0, 0, 99999999999, 1"] {
            assert_eq!(region_of(s), None, "{s}");
        }
    }

    #[test]
    fn the_capture_interval_goes_up_and_down_the_same_steps() {
        for shift in [false, true] {
            for start in [1u32, 10, 60, 600] {
                let up = next_interval(start, 1, shift);
                assert!(up > start);
            }
        }
        assert_eq!((next_interval(59, 1, false), next_interval(60, 1, false), next_interval(90, -1, false), next_interval(60, -1, false)), (60, 90, 60, 59));
        assert_eq!((next_interval(600, 1, false), next_interval(900, -1, false), next_interval(600, -1, false)), (900, 600, 570));
        // Never under a second or over a day.
        assert_eq!((next_interval(1, -1, true), next_interval(24 * 3600, 1, true)), (1, 24 * 3600));
    }

    #[test]
    fn a_thumbnail_always_has_one_side_with_a_size() {
        assert_eq!((thumb(16, 256, -1, false), thumb(16, 0, -1, false), thumb(0, 256, 1, false), thumb(2040, 0, 1, true)), (0, 16, 16, 2048));
    }
}
