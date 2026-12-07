//! About page: version, license, environment, files and folders, command line.

use std::sync::Mutex;
use std::time::{Duration, Instant};

use crate::ui::main_window::*;

const LICENSE_URL: &str = "https://www.gnu.org/licenses/gpl-3.0.html";
const GPUI_URL: &str = "https://gpui-ce.github.io/";
/// Versions listed under Changelog; GitHub has the older ones.
const CHANGELOG_VERSIONS: usize = 10;

/// Whether Tesseract and FFmpeg are installed. Looking them up walks `PATH`, so the
/// answer is reused for a few seconds instead of being checked on every frame.
fn external_tools() -> (bool, bool) {
    static CACHE: Mutex<Option<(Instant, (bool, bool))>> = Mutex::new(None);
    let mut c = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    match *c {
        Some((at, v)) if at.elapsed() < Duration::from_secs(10) => v,
        _ => {
            let v = (captare_tools::ocr::is_available(), captare_tools::video::ffmpeg_available());
            *c = Some((Instant::now(), v));
            v
        }
    }
}

/// The changelog, folded until its header is clicked.
fn changelog_card(t: &Theme, window: &mut Window, cx: &mut Context<MainWindow>) -> gpui::Div {
    let open = window.use_keyed_state("about-changelog-open", cx, |_, _| false);
    let fold = crate::ui::motion::fold("about-changelog-fold", *open.read(cx), window, cx);
    let header = div()
        .id("about-changelog-toggle")
        .flex()
        .flex_1()
        .min_w_0()
        .items_center()
        .gap_2()
        .py_1()
        .cursor_pointer()
        .child(crate::ui::motion::fold_arrow("chevron-right", 0.5, fold.progress, t.text_muted, 16.0))
        .child(div().min_w_0().truncate().text_sm().font_weight(gpui::FontWeight::SEMIBOLD).child(tr("Changelog")))
        .on_click(cx.listener(move |_, _, _, cx| {
            open.update(cx, |o, _| *o = !*o);
            cx.notify();
        }));
    card(None, t)
        .child(div().flex().items_center().gap_2().child(header).child(crate::ui::changelog::changelog_link("about-changelog-link", t)))
        .children(fold.visible().then(|| {
            // Part of the page, not a scrolling box: the wheel would move both at once.
            let newest = crate::changelog::built_in();
            let newest = &newest[..newest.len().min(CHANGELOG_VERSIONS)];
            fold.wrap(4.0, div().pt_2().pr_4().pb_2().pl_6().child(crate::ui::changelog::versions(newest, Some(env!("CARGO_PKG_VERSION")), t)))
        }))
}

impl MainWindow {
    pub(in crate::ui::main_window) fn page_about(&self, t: &Theme, window: &mut Window, cx: &mut Context<Self>) -> gpui::Div {
        let changelog = changelog_card(t, window, cx);
        let st = AppState::get(cx);
        let backend = st.capturer.try_lock().ok().and_then(|g| g.as_ref().map(|c| pretty_backend(c.backend_name()))).unwrap_or_else(|| tr("Not started").into());
        let hk = st.hotkeys.as_ref().map(|h| pretty_backend(h.backend_name())).unwrap_or_else(|| tr("Not active").into());
        // The desktop environment is a Linux matter.
        let session = if cfg!(target_os = "linux") { format!("{:?} ({})", captare_capture::session_kind(), captare_capture::services::current().name()) } else { format!("{:?}", captare_capture::session_kind()) };
        let (ocr, ffmpeg) = external_tools();
        let screenshots = st.config.output.screenshots_dir.clone();
        let text = |s: String| div().text_sm().child(s);
        let link = |id: &'static str, label: &'static str, url: &'static str| {
            button(id, label, ButtonKind::Ghost, t).text_color(t.accent).tooltip(tooltip_text(url)).on_click(move |_, _, cx| AppState::get(cx).commands.send(Command::OpenUrl { url: url.to_string() }))
        };
        // Label, path (truncated, full text in the tooltip) and a button that shows it.
        let path_row = |id: &'static str, label: &'static str, path: PathBuf, folder: bool| {
            let shown = path.display().to_string();
            let action = if folder { Command::OpenPath { path: path.clone() } } else { Command::RevealPath { path: path.clone() } };
            let is_screens = id == "about-shots";
            div()
                .flex()
                .items_center()
                .gap_3()
                .py_1()
                .child(div().w(px(150.0)).flex_none().text_sm().child(label))
                .child(
                    div()
                        .id(ElementId::Name(format!("{id}-path").into()))
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_xs()
                        .font_family("monospace")
                        .text_color(t.text_muted)
                        .tooltip(text_tooltip(shown.clone()))
                        .child(shown),
                )
                .child(icon_button("folder", if folder { tr("Open Folder") } else { tr("Show in Folder") }, t).id(id).size(px(28.0)).on_click(move |_, _, cx| {
                    if is_screens {
                        // Created when missing, like the sidebar entry.
                        AppState::get(cx).commands.send(Command::run(HotkeyAction::OpenScreenshotsFolder));
                    } else {
                        AppState::get(cx).commands.send(action.clone());
                    }
                }))
        };
        let commands = [
            ("captare region", tr("Capture a region")),
            ("captare fullscreen", tr("Capture the whole screen")),
            ("captare window", tr("Capture the active window")),
            ("captare screen-record", tr("Record a region of the screen")),
            ("captare upload FILE…", tr("Upload files")),
            ("captare edit FILE", tr("Open an image in the editor")),
            ("captare open PAGE", tr("Open a window or page")),
            ("captare --help", tr("Every command and option")),
        ];
        let mut cli = card(Some(tr("Command Line")), t);
        for (cmd, what) in commands {
            cli = cli.child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_x_4()
                    .py_0p5()
                    .child(div().w(px(200.0)).flex_none().text_sm().font_family("monospace").child(cmd))
                    .child(div().text_sm().text_color(t.text_muted).child(what)),
            );
        }
        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(div().flex().items_center().gap_3().child(icon_image()).child(heading(format!("Captare {}", env!("CARGO_PKG_VERSION")), t)))
            .child(muted(tr("Screenshots, recordings, annotation and sharing, written in Rust with gpui."), t))
            .child(
                card(Some(tr("About")), t)
                    .child(row(tr("Version"), None, text(env!("CARGO_PKG_VERSION").to_string()), t))
                    .child(row(tr("License"), None, div().flex().items_center().gap_2().child(text(env!("CARGO_PKG_LICENSE").to_string())).child(link("about-license", tr("View License"), LICENSE_URL)), t))
                    .child(row(tr("User Interface"), None, div().flex().items_center().gap_2().child(text(tr("gpui (community edition)").into())).child(link("about-gpui", tr("Website"), GPUI_URL)), t)),
            )
            .child(changelog)
            .child(
                card(Some(tr("Environment")), t)
                    .child(row(tr("Session"), None, text(session), t))
                    .child(row(tr("Capture Backend"), None, text(backend), t))
                    .child(row(tr("Global Shortcuts"), None, text(hk), t))
                    .child(row(tr("OCR (Tesseract)"), None, text(if ocr { tr("Available") } else { tr("Not installed") }.into()), t))
                    .child(row(tr("Video Tools (FFmpeg)"), None, text(if ffmpeg { tr("Available") } else { tr("Not installed") }.into()), t)),
            )
            .child(
                card(Some(tr("Files and Folders")), t)
                    .child(path_row("about-shots", tr("Screenshots Folder"), screenshots, true))
                    .child(path_row("about-config", tr("Settings File"), captare_core::paths::config_file(), false))
                    .child(path_row("about-history", tr("History Database"), captare_core::paths::history_db(), false))
                    .child(path_row("about-thumbs", tr("Thumbnails"), captare_core::paths::thumbnails_dir(), true)),
            )
            .child(cli)
    }
}
