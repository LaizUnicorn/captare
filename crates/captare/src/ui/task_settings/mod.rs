//! The Task Settings window: everything that decides what a capture, recording or upload
//! does, in one place with a list of pages and a search. It edits either the default
//! settings or those of one hotkey (workflow), where each group of settings is its own or
//! follows the defaults.

use std::collections::HashMap;

use captare_core::task::TaskGroup;
use captare_core::Config;
use gpui::{App, Context, ElementId, Global, ScrollHandle, SharedString, Window, WindowHandle, div, prelude::*, px};

use crate::i18n::tr;
use crate::state::AppState;
use crate::theme::{Theme, with_alpha};
use crate::ui::main_window::setting_rows::{self, Rows, card, row};
use crate::ui::menu::{self, Anchor, MenuItem, MenuState};
use crate::ui::motion::fold;
use crate::ui::widgets::*;

mod actions;
mod menus;
pub(crate) mod pages;

/// A page of the window.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskPage {
    /// What the hotkey does (only in a hotkey's window).
    Task,
    AfterCapture,
    AfterUpload,
    Destinations,
    Files,
    Notifications,
    Image,
    Effects,
    Capture,
    Region,
    Recording,
    Scrolling,
    Ocr,
    Upload,
    Actions,
    /// Only in the window of the defaults: folders are watched whatever hotkey is used.
    WatchFolders,
    /// Only in the window of the defaults: a pin has no hotkey's settings.
    Pin,
}

impl TaskPage {
    /// The list on the left: a heading above the pages that belong together.
    const LIST: [(&'static str, &'static [TaskPage]); 5] = {
        use crate::i18n::n_;
        use TaskPage::*;
        [
            (n_("Task"), &[Task, AfterCapture, AfterUpload, Destinations, Actions]),
            (n_("General"), &[Files, Notifications]),
            (n_("Image"), &[Image, Effects, Pin]),
            (n_("Capture"), &[Capture, Region, Recording, Scrolling, Ocr]),
            (n_("Upload"), &[Upload, WatchFolders]),
        ]
    };

    pub fn label(self) -> &'static str {
        match self {
            TaskPage::Task => tr("Hotkey"),
            TaskPage::AfterCapture => tr("After Capture"),
            TaskPage::AfterUpload => tr("After Upload"),
            TaskPage::Destinations => tr("Destinations"),
            TaskPage::Files => tr("File Naming"),
            TaskPage::Notifications => tr("Notifications"),
            TaskPage::Image => tr("Image File"),
            TaskPage::Effects => tr("Effects"),
            TaskPage::Capture => tr("Screenshot"),
            TaskPage::Region => tr("Region Selection"),
            TaskPage::Recording => tr("Screen Recording"),
            TaskPage::Scrolling => tr("Scrolling Capture"),
            TaskPage::Ocr => tr("Text Recognition"),
            TaskPage::Upload => tr("Uploads"),
            TaskPage::Actions => tr("Actions"),
            TaskPage::WatchFolders => tr("Watch Folders"),
            TaskPage::Pin => tr("Pin to Screen"),
        }
    }

    fn icon(self) -> &'static str {
        match self {
            TaskPage::Task => "keyboard",
            TaskPage::AfterCapture => "tasks",
            TaskPage::AfterUpload => "share",
            TaskPage::Destinations => "cloud",
            TaskPage::Files => "file",
            TaskPage::Notifications => "bell",
            TaskPage::Image => "image",
            TaskPage::Effects => "effects",
            TaskPage::Capture => "fullscreen",
            TaskPage::Region => "region",
            TaskPage::Recording => "record",
            TaskPage::Scrolling => "scroll",
            TaskPage::Ocr => "ocr",
            TaskPage::Upload => "upload",
            TaskPage::Actions => "workflow",
            TaskPage::WatchFolders => "folder",
            TaskPage::Pin => "pin",
        }
    }

    /// The group of settings the page edits.
    fn group(self) -> Option<TaskGroup> {
        use TaskGroup as G;
        Some(match self {
            TaskPage::Task | TaskPage::WatchFolders | TaskPage::Pin => return None,
            TaskPage::AfterCapture => G::AfterCapture,
            TaskPage::AfterUpload => G::AfterUpload,
            TaskPage::Destinations => G::Destinations,
            TaskPage::Files => G::Files,
            TaskPage::Notifications => G::Notifications,
            TaskPage::Image => G::Image,
            TaskPage::Effects => G::Effects,
            TaskPage::Capture => G::Capture,
            TaskPage::Region => G::Region,
            TaskPage::Recording => G::Recording,
            TaskPage::Scrolling => G::Scrolling,
            TaskPage::Ocr => G::Ocr,
            TaskPage::Upload => G::Upload,
            TaskPage::Actions => G::Actions,
        })
    }

    /// Whether the window of `hotkey` (else of the defaults) has the page.
    fn shown(self, hotkey: bool) -> bool {
        match self {
            TaskPage::Task => hotkey,
            TaskPage::WatchFolders | TaskPage::Pin => !hotkey,
            _ => true,
        }
    }

    /// The names of the page's settings, for the search on the Settings page.
    pub(crate) fn settings(self) -> Vec<&'static str> {
        match self {
            TaskPage::Task => vec![],
            TaskPage::AfterCapture => captare_core::AfterCaptureTask::all()
                .iter()
                .map(|a| tr(a.label()))
                .chain([tr("Quick Tasks"), tr("Printing"), tr("Margins"), tr("Rotate to Fit the Page"), tr("Shrink to Fit the Page"), tr("Enlarge to Fill the Page"), tr("Center on the Page")])
                .collect(),
            TaskPage::AfterUpload => captare_core::AfterUploadTask::all()
                .iter()
                .map(|a| tr(a.label()))
                .chain([tr("Link Format"), tr("Notification Text"), tr("Rewrite Links Matching"), tr("Force HTTPS"), tr("Shorten Long Links"), tr("Share URL"), tr("Your Copy Formats")])
                .collect(),
            TaskPage::Destinations => vec![tr("Images"), tr("Text"), tr("Files"), tr("URL Shortener"), tr("By File Type"), tr("Fallbacks When an Upload Fails")],
            TaskPage::Files => vec![tr("Folder"), tr("Second Folder"), tr("Organize Folders"), tr("Subfolder"), tr("File Name"), tr("If the File Exists"), tr("Save Text as a File"), tr("Text File Type"), tr("Save Links as Files"), tr("Link File Type"), tr("Next Counter Number")],
            TaskPage::Notifications => vec![tr("Style"), tr("Position"), tr("Screen"), tr("Shown For"), tr("Fade Out"), tr("Width"), tr("Left Click"), tr("Right Click"), tr("Middle Click"), tr("Buttons"), tr("Sounds"), tr("Finished"), tr("Action"), tr("Error")],
            TaskPage::Image => vec![tr("Format"), tr("PNG Compression"), tr("JPEG Quality"), tr("Use Another Format for Large Images"), tr("Thumbnails")],
            TaskPage::Effects => vec![tr("Add Image Effects"), tr("Beautify Image"), tr("Effect Presets")],
            // The first four have no effect on macOS.
            TaskPage::Capture => [tr("Show Mouse Cursor"), tr("Window Decorations"), tr("Window Shadow"), tr("Capture Animation")]
                .into_iter()
                .filter(|_| !cfg!(target_os = "macos"))
                .chain([tr("Capture Delay"), tr("Shutter Sound"), tr("Resolution"), tr("Enlarge With"), tr("Custom Region"), tr("Window by Title"), tr("Transparent Windows"), tr("Auto Capture"), tr("What to Capture"), tr("Time Between Captures"), tr("Stop After"), tr("Wait for Uploads")])
                .collect(),
            TaskPage::Region => vec![
                tr("Snap Selection to Windows"),
                tr("Snap Inside Windows"),
                tr("Only the Monitor With the Mouse"),
                tr("Mouse Buttons"),
                tr("Capture on Mouse Release"),
                tr("Annotation Toolbar"),
                tr("Quick Action Toolbar"),
                tr("Multiple Regions"),
                tr("Preset Sizes"),
                tr("Dim the Screen"),
                tr("Crosshair"),
                tr("Selection Info"),
                tr("Magnifier in Region Selection"),
                tr("Magnifier Shape"),
                tr("Magnifier Grid"),
                tr("Magnifier Zoom"),
                tr("Screen Color Picker"),
            ],
            TaskPage::Recording => vec![
                tr("Show Cursor"),
                tr("Countdown"),
                tr("Time Limit"),
                tr("Recording Border"),
                tr("Save Recordings To"),
                tr("Resolution"),
                tr("Enlarge With"),
                tr("Video Format"),
                tr("Video Codec"),
                tr("Encoder"),
                tr("Quality"),
                tr("Frame Rate"),
                tr("System Audio"),
                tr("Microphone"),
                tr("Output Device"),
                tr("Microphone Device"),
                tr("System Volume"),
                tr("Microphone Volume"),
                tr("Follow a Moving Window"),
                tr("Ask Before Discarding"),
                tr("Show the Webcam"),
                tr("Webcam"),
                tr("Animated Format"),
                tr("Animated Frame Rate"),
            ],
            TaskPage::Scrolling => vec![tr("Scroll Automatically"), tr("Start at the Top"), tr("Scroll Amount"), tr("Wait Between Frames"), tr("Scroll With"), tr("Use the Real Mouse Wheel"), tr("Most Frames"), tr("Show the Result First")],
            TaskPage::Ocr => vec![tr("Recognizer"), tr("Language"), tr("OCR Languages"), tr("Copy Text to Clipboard"), tr("Show Result Window"), tr("Single Line")],
            TaskPage::Upload => vec![tr("Random File Names"), tr("Shorten Copied Links"), tr("Upload Clipboard Text as File"), tr("After Capture Tasks for Picture Files"), tr("After Capture Tasks for Copied Pictures")],
            TaskPage::Actions => vec![tr("Program"), tr("Arguments"), tr("Add Action")],
            TaskPage::WatchFolders => vec![tr("Add Folder…"), tr("Include Subfolders"), tr("Upload With"), tr("Move to Screenshots Folder")],
            TaskPage::Pin => vec![tr("Size"), tr("Opacity"), tr("Opens In"), tr("Border"), tr("Shadow")],
        }
    }

    pub(crate) fn all(hotkey: bool) -> impl Iterator<Item = TaskPage> {
        Self::LIST.into_iter().flat_map(|(_, p)| p.iter().copied()).filter(move |p| p.shown(hotkey))
    }
}

/// Whose settings a window edits.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Target {
    Defaults,
    /// A workflow, by where it was and its name (the list can be reordered meanwhile).
    Workflow(usize, String),
}

impl Target {
    /// Where the workflow is now; `None` when it was removed.
    fn index(&self, c: &Config) -> Option<usize> {
        let Target::Workflow(i, name) = self else { return None };
        if c.workflows.get(*i).is_some_and(|w| w.name == *name) {
            return Some(*i);
        }
        c.workflows.iter().position(|w| w.name == *name)
    }

    /// The settings in force for it.
    fn settings(&self, c: &Config) -> Config {
        self.index(c).map_or_else(|| c.clone(), |i| c.for_workflow_at(i))
    }

    fn change(&self, c: &mut Config, group: TaskGroup, f: impl FnOnce(&mut Config)) {
        match self {
            Target::Defaults => f(c),
            Target::Workflow(..) => {
                if let Some(i) = self.index(c) {
                    c.edit_workflow(i, group, f);
                }
            }
        }
    }

    /// Change a setting and save.
    pub(super) fn edit(&self, group: TaskGroup, f: impl FnOnce(&mut Config), cx: &mut App) {
        AppState::update_config(cx, |c| self.change(c, group, f));
        if group == TaskGroup::Recording {
            // Another encoder or codec: find out which hardware encoder works with it.
            crate::ui::recording::warm_up(cx);
        }
    }
}

pub struct TaskWindow {
    target: Target,
    page: TaskPage,
    menu: MenuState<menus::Pick>,
    focus: gpui::FocusHandle,
    nav_scroll: ScrollHandle,
    /// The custom action whose details are open.
    action: Option<usize>,
    /// What was typed into fields that are stored in another form (an argument list).
    drafts: HashMap<String, String>,
    /// What the search box starts with, and how often it was set from outside.
    search: (u32, String),
    /// The title the window has.
    titled: String,
    /// The sound devices and webcams, looked for when their list is opened.
    speakers: Found,
    cameras: Found,
}

/// Devices to choose from.
#[derive(Default, Clone, PartialEq)]
enum Found {
    /// Not known yet.
    #[default]
    Looking,
    None(String),
    /// Whether it is a microphone, ID and name.
    Some(Vec<(bool, String, String)>),
}

/// A folder setting (see [`TaskWindow::folder`]).
struct Folder {
    key: &'static str,
    /// The folder dialog's title.
    title: &'static str,
    current: String,
    placeholder: &'static str,
    group: TaskGroup,
    set: fn(&mut Config, std::path::PathBuf),
    default: fn() -> std::path::PathBuf,
}

/// How a list is typed in one line (see [`TaskWindow::list`]).
struct List {
    write: fn(&[String]) -> String,
    read: fn(&str) -> Vec<String>,
    placeholder: &'static str,
}

#[derive(Default)]
struct Open(Vec<WindowHandle<TaskWindow>>);
impl Global for Open {}

/// Open the settings every capture and upload uses unless its hotkey has its own.
pub fn open(page: Option<TaskPage>, cx: &mut App) {
    show(Target::Defaults, page, None, cx);
}

/// [`open`] with `search` in the search box.
pub fn open_search(search: String, cx: &mut App) {
    show(Target::Defaults, None, Some(search), cx);
}

/// Open the settings of the workflow at `i`.
pub fn open_workflow(i: usize, cx: &mut App) {
    let Some(name) = AppState::config(cx).workflows.get(i).map(|w| w.name.clone()) else { return };
    show(Target::Workflow(i, name), None, None, cx);
}

/// The title of the window for `target`.
fn name_of(target: &Target) -> String {
    match target {
        Target::Defaults => tr("Task Settings").to_string(),
        Target::Workflow(_, name) => trf!("Task Settings for {hotkey}", hotkey = name),
    }
}

fn show(target: Target, page: Option<TaskPage>, search: Option<String>, cx: &mut App) {
    let mut open = std::mem::take(&mut cx.default_global::<Open>().0);
    let mut found = false;
    // Closed windows drop out of the list here.
    open.retain(|h| {
        h.update(cx, |w, window, cx| {
            let same = match (&w.target, &target) {
                (Target::Defaults, Target::Defaults) => true,
                (a, b) => a.index(AppState::config(cx)).is_some_and(|i| b.index(AppState::config(cx)) == Some(i)),
            };
            if same {
                found = true;
                if let Some(p) = page {
                    w.page = p;
                }
                if page.is_some() || search.is_some() {
                    w.search = (w.search.0 + 1, search.clone().unwrap_or_default());
                }
                w.menu.close();
                crate::ui::window::raise(window);
                cx.notify();
            }
        })
        .is_ok()
    });
    cx.default_global::<Open>().0 = open;
    if found {
        return;
    }
    let hotkey = target != Target::Defaults;
    let page = page.filter(|p| p.shown(hotkey)).unwrap_or(if hotkey { TaskPage::Task } else { TaskPage::AfterCapture });
    let titled = name_of(&target);
    let opts = crate::ui::window::tool_window_options(&titled, 960.0, 680.0, (640.0, 420.0), cx);
    let made = crate::ui::window::open(cx, opts, move |window, cx| {
        crate::ui::window::trace_first_frame("Task Settings", window);
        // What was just typed is saved even when the window closes right after.
        crate::ui::csd::on_close(window, cx, |_, cx| {
            crate::ui::main_window::flush_edits(cx);
            true
        });
        cx.new(|cx| {
            let focus = cx.focus_handle();
            focus.focus(window, cx);
            TaskWindow {
                target,
                page,
                menu: MenuState::new(),
                focus,
                nav_scroll: ScrollHandle::new(),
                action: None,
                drafts: HashMap::new(),
                search: (0, search.unwrap_or_default()),
                titled,
                speakers: Found::Looking,
                cameras: Found::Looking,
            }
        })
    });
    match made {
        Ok(h) => {
            #[cfg(windows)]
            let _ = h.update(cx, |_, window, _| crate::ui::window::raise(window));
            cx.default_global::<Open>().0.push(h);
        }
        Err(e) => log::error!("cannot open the task settings window: {e:#}"),
    }
}

impl TaskWindow {
    /// A text field bound to a setting of `group`.
    #[allow(clippy::too_many_arguments)]
    fn text(&mut self, key: &str, current: String, placeholder: &'static str, group: TaskGroup, set: impl FnOnce(&mut Config, String), window: &mut Window, cx: &mut Context<Self>) -> gpui::Div {
        let (edited, el) = edited_text_field(ElementId::Name(format!("ts-{key}").into()), &current, placeholder.into(), window, cx);
        if let Some(now) = edited {
            self.target.change(&mut AppState::get_mut(cx).config, group, |c| set(c, now));
            crate::ui::main_window::save_soon(cx);
            notify_after_draw(cx);
        }
        // Folders and templates can be longer than the field: all of it on hover.
        let d = div().w_full().min_w_0();
        if current.chars().count() > 24 {
            return d.child(div().id(ElementId::Name(format!("ts-{key}-full").into())).w_full().min_w_0().tooltip(text_tooltip(current)).child(el));
        }
        d.child(el)
    }

    /// [`Self::text`] for a list typed as one line. What was typed stays as typed while it
    /// means the same list.
    #[allow(clippy::too_many_arguments)]
    fn list(&mut self, key: &str, now: &[String], form: List, group: TaskGroup, set: impl FnOnce(&mut Config, Vec<String>), window: &mut Window, cx: &mut Context<Self>) -> gpui::Div {
        let shown = self.drafts.get(key).filter(|d| (form.read)(d) == now).cloned().unwrap_or_else(|| (form.write)(now));
        let (edited, el) = edited_text_field(ElementId::Name(format!("ts-{key}").into()), &shown, form.placeholder.into(), window, cx);
        if let Some(typed) = edited {
            let value = (form.read)(&typed);
            self.drafts.insert(key.to_string(), typed);
            self.target.change(&mut AppState::get_mut(cx).config, group, |c| set(c, value));
            crate::ui::main_window::save_soon(cx);
            notify_after_draw(cx);
        }
        div().w_full().min_w_0().child(el)
    }

    fn toggle(&self, id: &str, on: bool, group: TaskGroup, f: impl Fn(&mut Config) + 'static, t: &Theme) -> gpui::Stateful<gpui::Div> {
        let target = self.target.clone();
        switch(ElementId::Name(format!("ts-{id}").into()), on, t).on_click(move |_, _, cx| target.edit(group, &f, cx))
    }

    fn choose<T: Clone + PartialEq + 'static>(&self, id: &str, options: &[(T, &'static str)], selected: &T, group: TaskGroup, f: impl Fn(&mut Config, T) + Clone + 'static, t: &Theme) -> setting_rows::Choices {
        let target = self.target.clone();
        setting_rows::segmented(
            &format!("ts-{id}"),
            options,
            selected,
            move |v, cx| {
                let f = f.clone();
                target.edit(group, move |c| f(c, v), cx);
            },
            t,
        )
    }

    /// `f` gets the direction (-1 or 1) and whether Shift was held.
    #[allow(clippy::too_many_arguments)]
    fn step(&self, id: &str, shown: String, width: f32, group: TaskGroup, f: impl Fn(&mut Config, i64, bool) + Clone + 'static, t: &Theme, cx: &mut Context<Self>) -> gpui::Div {
        stepper(&format!("ts-{id}"), shown, width, false, t, cx, move |w, dir, shift, cx| {
            let f = f.clone();
            let target = w.target.clone();
            target.edit(group, move |c| f(c, dir, shift), cx);
        })
    }

    /// A folder field with a Browse button.
    fn folder(&mut self, f: Folder, t: &Theme, window: &mut Window, cx: &mut Context<Self>) -> gpui::Div {
        let Folder { key, title, current, placeholder, group, set, default } = f;
        // Empty: back to the default folder (never the working directory).
        let typed = move |c: &mut Config, v: String| set(c, if v.trim().is_empty() { default() } else { captare_core::fsutil::expand_home(v.trim()) });
        let field = self.text(key, current, placeholder, group, typed, window, cx);
        let target = self.target.clone();
        let browse = button(ElementId::Name(format!("ts-{key}-browse").into()), tr("Browse…"), ButtonKind::Normal, t).on_click(move |_, _, cx| {
            let target = target.clone();
            cx.spawn(async move |cx| {
                let r = cx.background_spawn(async move { crate::ui::dialogs::open_file_dialog(title, false, true, &[]) }).await;
                cx.update(|cx| match r {
                    Ok(dirs) => {
                        if let Some(d) = dirs.into_iter().next() {
                            target.edit(group, |c| set(c, d), cx);
                        }
                    }
                    Err(e) => crate::pipeline::error(tr("File dialog failed"), &e, cx),
                });
            })
            .detach();
        });
        div().flex().items_center().gap_2().w(px(440.0)).max_w_full().child(div().flex_1().min_w_0().child(field)).child(browse)
    }

    /// A drop-down button for `which`.
    fn pick(&self, which: menus::Pick, label: impl Into<SharedString>, t: &Theme, cx: &mut Context<Self>) -> gpui::Stateful<gpui::Div> {
        let open = self.menu.open == Some(which);
        button(ElementId::Name(format!("ts-pick-{which:?}").into()), "", if open { ButtonKind::Primary } else { ButtonKind::Normal }, t)
            .min_w(px(170.0))
            .max_w(px(280.0))
            .justify_between()
            .child(div().min_w_0().truncate().child(label.into()))
            .child(icon("chevron-down", if open { t.accent_text } else { t.text_muted }, 14.0))
            .on_click(cx.listener(move |w, ev: &gpui::ClickEvent, window, cx| {
                if w.menu.open == Some(which) {
                    w.menu.close();
                } else {
                    w.menu.show(which, Anchor::Point(ev.position()));
                    w.look_for(which, cx);
                    w.focus.focus(window, cx);
                }
                cx.notify();
            }))
    }

    /// Find the devices the list `which` offers.
    fn look_for(&mut self, which: menus::Pick, cx: &mut Context<Self>) {
        use captare_capture::record::{SoundSource, sound_devices};
        let camera = match which {
            menus::Pick::Camera => true,
            menus::Pick::Speaker | menus::Pick::Microphone => false,
            _ => return,
        };
        cx.spawn(async move |this, cx| {
            let found = cx.background_spawn(async move {
                let list = if camera {
                    captare_capture::webcam::list().map(|v| v.into_iter().map(|c| (false, c.id, c.name)).collect::<Vec<_>>())
                } else {
                    sound_devices().map(|v| v.into_iter().map(|d| (d.source == SoundSource::Microphone, d.id, d.name)).collect())
                };
                match list {
                    Ok(v) => Found::Some(v),
                    Err(e) => {
                        log::warn!("no list of {}: {e:#}", if camera { "webcams" } else { "sound devices" });
                        Found::None(e.to_string())
                    }
                }
            });
            let found = found.await;
            let _ = this.update(cx, |w, cx| {
                *(if camera { &mut w.cameras } else { &mut w.speakers }) = found;
                cx.notify();
            });
        })
        .detach();
    }

    /// The switch between a hotkey's own settings and the defaults, above a page.
    fn own_switch(&self, page: TaskPage, own: bool, t: &Theme) -> Option<Rows> {
        let group = page.group()?;
        if self.target == Target::Defaults {
            return None;
        }
        let target = self.target.clone();
        Some(card(None, t).child(row(
            tr("Use Own Settings for This Hotkey"),
            Some(if own { tr("Changes here apply to this hotkey only") } else { tr("Uses the default task settings") }),
            switch(ElementId::Name(format!("ts-own-{page:?}").into()), own, t).on_click(move |_, _, cx| {
                AppState::update_config(cx, |c| {
                    if let Some(i) = target.index(c) {
                        c.set_workflow_own(i, group, !own);
                    }
                });
            }),
            t,
        )))
    }

    fn nav(&self, c: &Config, searching: bool, t: &Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let hotkey = self.target != Target::Defaults;
        let at = self.target.index(c);
        let mut nav = div().id("ts-nav").flex_1().min_h_0().flex().flex_col().gap_0p5().p_2().overflow_y_scroll().track_scroll(&self.nav_scroll);
        for (heading, pages) in TaskPage::LIST {
            nav = nav.child(div().flex_none().px_3().pt_2().pb_1().text_xs().font_weight(gpui::FontWeight::SEMIBOLD).text_color(t.text_muted).child(tr(heading)));
            for &p in pages.iter().filter(|p| p.shown(hotkey)) {
                let sel = p == self.page && !searching;
                let hover = t.surface_hover;
                let own = p.group().is_some_and(|g| at.is_some_and(|i| c.workflow_has_own(i, g)));
                nav = nav.child(
                    div()
                        .id(ElementId::Name(format!("ts-nav-{p:?}").into()))
                        .flex()
                        .flex_none()
                        .items_center()
                        .gap_3()
                        .px_3()
                        .min_h(px(32.0))
                        .py(px(3.0))
                        .rounded(px(t.radius))
                        .cursor_pointer()
                        .text_sm()
                        .when(sel, |d| d.bg(t.selection_bg()))
                        .when(!sel, |d| d.hover(move |s| s.bg(hover)))
                        .child(icon(p.icon(), if sel { t.accent } else { t.text_muted }, 16.0))
                        .child(div().flex_1().min_w_0().line_clamp(2).child(p.label()))
                        // A dot on the pages this hotkey has its own settings for.
                        .when(own, |d| d.child(div().id(ElementId::Name(format!("ts-own-dot-{p:?}").into())).flex_none().size(px(8.0)).rounded_full().bg(t.accent).tooltip(tooltip_text(tr("Own settings")))))
                        .on_click(cx.listener(move |w, _, _, cx| {
                            w.page = p;
                            w.menu.close();
                            // Leaves a search: the page is shown whole.
                            w.search = (w.search.0 + 1, String::new());
                            cx.notify();
                        })),
                );
            }
        }
        div().w(px(220.0)).flex_none().h_full().flex().flex_col().bg(t.bg_alt).border_r_1().border_color(t.border).child(nav.child(crate::ui::scroll::bar("ts-nav", &self.nav_scroll)))
    }
}

impl Render for TaskWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = Theme::get(cx).clone();
        // The hotkey was given another name.
        let name = name_of(&self.target);
        if name != self.titled {
            crate::ui::csd::set_title(window, &crate::ui::window::title(&name));
            self.titled = name;
        }
        let gone = self.target != Target::Defaults && self.target.index(AppState::config(cx)).is_none();
        let (field, search) = {
            let key = ElementId::Name(format!("ts-search-{}", self.search.0).into());
            let (state, field) = search_field(key, self.search.1.clone(), tr("Search settings"), window, cx);
            (field, state.read(cx).as_str().to_string())
        };
        let searching = !search.trim().is_empty();
        let content = if gone {
            div().child(muted(tr("This hotkey was removed."), &t))
        } else {
            // The settings in force: the defaults, with the hotkey's own in their place.
            let shown = self.target.settings(AppState::config(cx));
            let hotkey = self.target != Target::Defaults;
            let mut cards: Vec<Rows> = Vec::new();
            let pages: Vec<TaskPage> = if searching { TaskPage::all(hotkey).collect() } else { vec![self.page] };
            for p in pages {
                let own = !hotkey || p.group().is_none_or(|g| self.target.index(AppState::config(cx)).is_some_and(|i| AppState::config(cx).workflow_has_own(i, g)));
                if !searching {
                    cards.extend(self.own_switch(p, own, &t));
                }
                // A search shows everything; changing something there makes it the hotkey's own.
                if own || searching {
                    let mut page = self.page_cards(p, &shown, &t, window, cx);
                    // The page's heading says it already.
                    if !searching && let Some(first) = page.first_mut() {
                        first.drop_title(p.label());
                    }
                    cards.extend(page);
                }
            }
            let found = setting_rows::render(cards, &search, &t);
            let none = found.is_empty();
            div()
                .flex()
                .flex_col()
                .gap_3()
                .child(heading(if searching { tr("Search Results") } else { self.page.label() }, &t))
                .children(found)
                .when(none && searching, |d| d.child(muted(search_problem(&search).unwrap_or_else(|| tr("No settings match your search.").into()), &t)))
        };
        let items = self.menu.open.map(|k| self.menu_items(k, cx));
        let ent = cx.entity();
        let menus = items.map(|i| menu::render(&i, &self.menu, 0.0, window, &ent, |w: &mut TaskWindow| &mut w.menu, &t)).unwrap_or_default();
        let config = AppState::config(cx).clone();
        let nav = self.nav(&config, searching, &t, cx).into_any_element();
        // An id per page: each one opens at its top.
        let id = ("ts-page", if searching { usize::MAX } else { self.page as usize });
        let root = div()
            .id("task-settings")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|w, ev: &gpui::KeyDownEvent, window, cx| {
                if ev.keystroke.key != "escape" {
                    return;
                }
                if w.menu.is_open() {
                    w.menu.close();
                } else if !w.focus.is_focused(window) && w.focus.contains_focused(window, cx) {
                    // Escape in a text field leaves it.
                    w.focus.focus(window, cx);
                } else {
                    return;
                }
                cx.stop_propagation();
                cx.notify();
            }))
            .relative()
            .size_full()
            .flex()
            .bg(t.bg)
            .text_color(t.text)
            .theme_font(&t)
            .text_size(px(t.font_size))
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .min_h_0()
                    .h_full()
                    .child(nav)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .flex()
                                    .flex_none()
                                    .items_center()
                                    .gap_2()
                                    .px_5()
                                    .py_3()
                                    .border_b_1()
                                    .border_color(with_alpha(t.border, 0.6))
                                    .child(div().flex_1().min_w_0().child(field))
                                    .child(search_help("ts-search-help", &search, &t)),
                            )
                            .child(div().flex_1().min_h_0().child(crate::ui::scroll::scrolls(id, div().id(id).size_full().child(div().w_full().p_5().child(content))))),
                    ),
            )
            .children(menus);
        crate::ui::csd::frame(root, window, cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use captare_core::HotkeyAction;

    #[test]
    fn every_group_has_a_page_and_every_page_is_listed() {
        for hotkey in [false, true] {
            let pages: Vec<_> = TaskPage::all(hotkey).collect();
            assert!(pages.iter().enumerate().all(|(i, p)| !pages[..i].contains(p)), "listed once");
            for g in TaskGroup::ALL {
                assert_eq!(pages.iter().filter(|p| p.group() == Some(g)).count(), 1, "{g:?}");
            }
        }
        assert!(TaskPage::all(true).any(|p| p == TaskPage::Task) && !TaskPage::all(false).any(|p| p == TaskPage::Task));
    }

    #[test]
    fn a_window_follows_its_hotkey_and_changes_only_that() {
        let mut c = Config::default();
        let named = |n: &str| captare_core::Workflow { name: n.into(), ..captare_core::Workflow::new(HotkeyAction::Ocr, None) };
        c.workflows = vec![named("a"), named("b")];
        let b = Target::Workflow(1, "b".into());
        b.change(&mut c, TaskGroup::Recording, |c| c.recording.fps = 60);
        assert_eq!((c.recording.fps, c.for_workflow_at(0).recording.fps, b.settings(&c).recording.fps), (30, 30, 60));
        // Moved up, then removed: nothing else is changed in its place.
        c.workflows.swap(0, 1);
        assert_eq!((b.index(&c), b.settings(&c).recording.fps), (Some(0), 60));
        c.workflows.remove(0);
        let before = c.clone();
        b.change(&mut c, TaskGroup::Recording, |c| c.recording.fps = 24);
        assert_eq!((b.index(&c), &c), (None, &before));
        Target::Defaults.change(&mut c, TaskGroup::Recording, |c| c.recording.fps = 24);
        assert_eq!(c.recording.fps, 24);
    }
}
