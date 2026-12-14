//! Hotkey Settings (ShareX's hotkey list): one row per workflow with its task, an edit
//! button, the hotkey (click, then press the keys) and whether it is registered; a
//! toolbar adds, removes, edits, duplicates, reorders and resets them.

use crate::ui::main_window::*;
use crate::ui::motion;
use gpui::{Div, Rgba, Stateful};

/// The page's own state: the selected row, the row whose task settings are open and the
/// row whose hotkey is being recorded.
#[derive(Default)]
pub(in crate::ui::main_window) struct HotkeyUi {
    pub selected: Option<usize>,
    pub editing: Option<usize>,
    pub recording: Option<usize>,
    /// "Reset…" was clicked once and asks for a second click.
    pub reset_confirm: bool,
}

/// The groups of ShareX's task menu.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Group {
    Upload,
    ScreenCapture,
    ScreenRecord,
    Tools,
    Other,
}

impl Group {
    const ALL: [Group; 5] = [Group::Upload, Group::ScreenCapture, Group::ScreenRecord, Group::Tools, Group::Other];

    fn of(a: &HotkeyAction) -> Group {
        use HotkeyAction as A;
        match a {
            A::Capture(_) | A::StartAutoCapture | A::StopAutoCapture | A::AutoCapture | A::ScrollingCapture => Group::ScreenCapture,
            A::ScreenRecord
            | A::ScreenRecordGif
            | A::ScreenRecordActiveWindow
            | A::ScreenRecordFullscreen
            | A::StopRecording
            | A::ScreenRecordCustomRegion
            | A::ScreenRecordGifCustomRegion
            | A::ScreenRecordGifActiveWindow
            | A::StartScreenRecordLastRegion
            | A::ScreenRecordGifLastRegion
            | A::PauseRecording
            | A::AbortRecording => Group::ScreenRecord,
            A::UploadFile | A::UploadFolder | A::UploadClipboardWithViewer | A::StopUploads | A::UploadClipboard | A::UploadText | A::UploadUrl | A::DragDropUpload | A::ShortenUrl => Group::Upload,
            A::OpenMainWindow | A::OpenHistory | A::OpenImageHistory | A::OpenScreenshotsFolder | A::OpenSettings | A::ActionsToolbar | A::ToggleHotkeys | A::RunWorkflow(_) | A::Exit => Group::Other,
            _ => Group::Tools,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Group::Upload => tr("Upload"),
            Group::ScreenCapture => tr("Screen Capture"),
            Group::ScreenRecord => tr("Screen Record"),
            Group::Tools => tr("Tools"),
            Group::Other => tr("Other"),
        }
    }

    fn icon(self) -> &'static str {
        match self {
            Group::Upload => "upload",
            Group::ScreenCapture => "region",
            Group::ScreenRecord => "record",
            Group::Tools => "tools",
            Group::Other => "more",
        }
    }
}

/// The icon of a task (the same ones as the sidebar's menus).
pub(crate) fn action_icon(a: &HotkeyAction) -> &'static str {
    use CaptureKind as C;
    use HotkeyAction as A;
    match a {
        A::Capture(C::Fullscreen) => "fullscreen",
        A::Capture(C::ActiveMonitor | C::Monitor(_)) => "monitor",
        A::Capture(C::ActiveWindow) => "window",
        A::Capture(C::WindowPick) => "select",
        A::Capture(C::RegionFreehand) => "freehand",
        A::Capture(C::CustomRegion) => "crop",
        A::Capture(C::LastRegion) => "last",
        A::Capture(_) => "region",
        A::StartAutoCapture | A::StopAutoCapture | A::AutoCapture => "timer",
        A::ScrollingCapture => "scroll",
        A::Ocr => "ocr",
        A::ScreenRecordGif | A::ScreenRecordGifCustomRegion | A::ScreenRecordGifActiveWindow | A::ScreenRecordGifLastRegion => "gif",
        A::PauseRecording => "pause",
        A::StopRecording | A::AbortRecording | A::StopUploads => "stop",
        A::ScreenRecord | A::ScreenRecordActiveWindow | A::ScreenRecordFullscreen | A::ScreenRecordCustomRegion | A::StartScreenRecordLastRegion => "record",
        A::UploadClipboard | A::UploadClipboardWithViewer | A::ClipboardViewer | A::PinToScreenFromClipboard => "clipboard",
        A::UploadText => "text",
        A::UploadUrl | A::ShortenUrl => "link",
        A::UploadFolder | A::DirectoryIndexer | A::OpenScreenshotsFolder => "folder",
        A::UploadFile => "file",
        A::DragDropUpload => "drop",
        A::ColorPicker | A::PhotoEditor => "palette",
        A::ScreenColorPicker => "color",
        A::Ruler | A::ClassicRuler => "ruler",
        A::PinToScreen | A::PinToScreenFromFile => "pin",
        A::PinToScreenCloseAll => "close",
        A::MouseHighlighter => "cursor",
        A::ImageEditor => "edit",
        A::ImageEffects | A::ImageBeautifier => "effects",
        A::ImageCombiner => "combine",
        A::ImageSplitter | A::ImageComparer => "split",
        A::ImageResizer => "fit",
        A::ImageWatermark => "text",
        A::ImageMetadata => "info",
        A::StripMetadata => "clear",
        A::BackgroundRemover => "eraser",
        A::PixelEditor => "pixelate",
        A::AnimatedGifMaker => "gif",
        A::AnimatedGifTrimmer | A::VideoTrimmer => "cut",
        A::VideoPlayer => "play",
        A::VideoConverter => "video",
        A::AnalyzeImage | A::InspectWindow => "search",
        A::RemoteStorageBrowser => "cloud",
        A::BorderlessWindow => "window",
        A::ImageThumbnailer | A::VideoThumbnailer => "grid",
        A::QrCode | A::QrCodeScanRegion | A::QrCodeScanScreen => "qr",
        A::HashChecker => "hash",
        A::MonitorTest => "test",
        A::OpenMainWindow => "home",
        A::OpenHistory | A::OpenImageHistory => "history",
        A::OpenSettings => "settings",
        A::ToggleHotkeys => "keyboard",
        A::ActionsToolbar => "toolbar",
        A::RunWorkflow(_) => "workflow",
        A::Exit => "window-close",
        _ => "image",
    }
}

/// Whether an action is one of the tools.
#[cfg(test)]
pub(crate) fn is_tool(a: &HotkeyAction) -> bool {
    Group::of(a) == Group::Tools
}

/// Every action, grouped as in ShareX's task menu, then `workflows` by name; `pick` gets the
/// chosen one.
pub(in crate::ui::main_window) fn action_menu(current: Option<&HotkeyAction>, workflows: Vec<String>, pick: impl Fn(HotkeyAction, &mut App) + Clone + 'static) -> Vec<MenuItem> {
    let all = HotkeyAction::all();
    let mut menu: Vec<MenuItem> = Group::ALL
        .into_iter()
        .map(|g| {
            let items = all
                .iter()
                .filter(|a| Group::of(a) == g)
                .map(|a| {
                    let (a2, pick) = (a.clone(), pick.clone());
                    let item = MenuItem::action(crate::i18n::action_label(a), move |_, cx| pick(a2.clone(), cx)).icon(action_icon(a));
                    if current == Some(a) { item.checked(true) } else { item }
                })
                .collect();
            let sub = MenuItem::submenu(g.label(), items).icon(g.icon());
            if current.is_some_and(|c| Group::of(c) == g && !matches!(c, HotkeyAction::RunWorkflow(_))) { sub.checked(true) } else { sub }
        })
        .collect();
    if !workflows.is_empty() {
        let chosen = |n: &str| matches!(current, Some(HotkeyAction::RunWorkflow(c)) if c == n);
        let any = workflows.iter().any(|n| chosen(n));
        let items = workflows
            .into_iter()
            .map(|n| {
                let (on, label, pick) = (chosen(&n), n.clone(), pick.clone());
                let item = MenuItem::action(label, move |_, cx| pick(HotkeyAction::RunWorkflow(n.clone()), cx)).icon("workflow");
                if on { item.checked(true) } else { item }
            })
            .collect();
        let sub = MenuItem::submenu(tr("Workflows"), items).icon("workflow");
        menu.push(if any { sub.checked(true) } else { sub });
    }
    menu
}

/// Where the groups of a row of action buttons change.
pub(crate) fn same_group(a: &HotkeyAction, b: &HotkeyAction) -> bool {
    Group::of(a) == Group::of(b)
}

/// How a row's hotkey stands, for the icon at its end.
#[derive(Debug, PartialEq)]
enum Status {
    /// Registered and working.
    Active,
    /// No hotkey, or the row is turned off.
    Unset(&'static str),
    /// Set but not working; why.
    Problem(String),
    /// Set and fine, but not registered right now (paused, off, not applied yet).
    Idle(&'static str),
}

/// Apply the workflows' shortcuts after an edit, as ShareX does. Through the desktop's
/// portal (Wayland) every registration can show a dialog, so there the page keeps its
/// Apply button instead.
fn shortcuts_changed(cx: &mut App) {
    crate::app::report_save(&AppState::config(cx).save(), cx);
    let portal = AppState::get(cx).hotkeys.as_ref().map(|h| h.backend_name()) == Some("portal");
    if !portal {
        crate::app::start_hotkeys(cx);
    }
    cx.refresh_windows();
}

impl MainWindow {
    pub(in crate::ui::main_window) fn page_workflows(&mut self, t: &Theme, window: &mut Window, cx: &mut Context<Self>) -> gpui::Div {
        let workflows = AppState::config(cx).workflows.clone();
        let general = AppState::config(cx).general.clone();
        let off = general.hotkey_backend == captare_core::config::HotkeyBackend::None;
        let active = AppState::get(cx).hotkeys.as_ref().map(|h| h.backend_name());
        // KDE Plasma's kglobalaccel: the keys live in System Settings and follow both ways.
        let synced = AppState::get(cx).hotkeys.as_ref().is_some_and(|h| h.synced_with_desktop());
        let backend = match active {
            _ if off => tr("Off (turn them on in Settings → General)").to_string(),
            Some(_) if synced => tr("KDE Plasma Global Shortcuts").to_string(),
            Some(b) => pretty_backend(b),
            None if general.hotkeys_enabled => tr("Not Active").into(),
            None => tr("Paused").into(),
        };
        let portal = active == Some("portal");
        let pending = crate::app::hotkeys_pending(cx);
        // Through the portal the desktop owns the keys: it takes Captare's only as a
        // suggestion the first time, so say where it kept a different one.
        let kept = if (portal || synced) && !pending { captare_capture::hotkeys::kept_keys(&crate::app::hotkey_bindings(&workflows)) } else { Vec::new() };
        let taken = if active.is_some() { captare_capture::hotkeys::unavailable_keys() } else { Vec::new() };
        let desktop_name = captare_capture::services::current().name();
        let n = workflows.len();
        if self.hk.selected.is_some_and(|i| i >= n) {
            self.hk.selected = n.checked_sub(1);
        }
        if self.hk.editing.is_some_and(|i| i >= n) {
            self.hk.editing = None;
        }
        let sel = self.hk.selected;
        // Renamed rows change the registered ids: re-apply as soon as the page sees it
        // (not through the portal, where it may show a dialog, and not while recording).
        if pending && !portal && active.is_some() && self.hk.recording.is_none() {
            cx.defer(crate::app::start_hotkeys);
        }

        let mut list = div().flex().flex_col().gap_1();
        for (i, w) in workflows.iter().enumerate() {
            let duplicate = workflows.iter().filter(|o| o.name == w.name).count() > 1;
            let problem = shortcut_problem(i, &workflows);
            let kept_note = kept.iter().find(|k| k.id == w.name).map(|k| {
                if k.assigned.is_empty() {
                    trf!("{desktop} assigned no key to this shortcut (it may be taken). Set one in Desktop Shortcut Settings…", desktop = desktop_name)
                } else {
                    trf!("{desktop} uses {key} for this shortcut. To change it, use Desktop Shortcut Settings…", desktop = desktop_name, key = k.assigned.clone())
                }
            });
            let shortcut = w.shortcut.as_deref().map(str::trim).filter(|s| !s.is_empty());
            let status = if !w.enabled {
                Status::Unset(tr("Turned off"))
            } else if shortcut.is_none() {
                Status::Unset(tr("No hotkey"))
            } else if let Some(p) = problem.clone() {
                Status::Problem(p)
            } else if duplicate {
                Status::Problem(tr("Another workflow has this name: shortcuts and `workflow:<name>` run the first one.").to_string())
            } else if shortcut.is_some_and(|s| taken.iter().any(|k| k == s)) {
                Status::Problem(tr("Another program (ShareX, for example) already uses this hotkey.").to_string())
            } else if kept.iter().any(|k| k.id == w.name && k.assigned.is_empty()) {
                Status::Problem(kept_note.clone().unwrap_or_default())
            } else if off {
                Status::Idle(tr("Global shortcuts are off"))
            } else if !general.hotkeys_enabled {
                Status::Idle(tr("Hotkeys are paused"))
            } else if pending {
                Status::Idle(tr("Not applied yet"))
            } else if active.is_none() {
                Status::Idle(tr("Not Active"))
            } else {
                Status::Active
            };
            let selected = sel == Some(i);
            let editing = self.hk.editing == Some(i);
            let row = div()
                .id(ElementId::Name(format!("hk-row-{i}").into()))
                .flex()
                .items_center()
                .gap_2()
                .p_1()
                .rounded(px(t.radius))
                .when(selected, |d| d.bg(t.selection_bg()))
                .when(!selected, |d| d.hover(|s| s.bg(t.surface_hover)))
                .on_click(cx.listener(move |mw, _, _, cx| {
                    mw.hk.selected = Some(i);
                    mw.hk.reset_confirm = false;
                    cx.notify();
                }))
                .child(self.task_button(i, w, t, cx))
                .child(
                    bare_icon_button("edit", ElementId::Name(format!("hk-edit-{i}").into()), t)
                        .when(editing, |b| b.bg(t.selection_bg()))
                        .tooltip(tooltip_text(tr("Edit Task…")))
                        .on_click(cx.listener(move |mw, _, _, cx| {
                            mw.hk.selected = Some(i);
                            mw.hk.editing = if mw.hk.editing == Some(i) { None } else { Some(i) };
                            cx.notify();
                        })),
                )
                .child(self.hotkey_button(i, shortcut, t, cx))
                .child(status_icon(i, &status, t));
            list = list.child(row);
            let fold = motion::fold(ElementId::Name(format!("hk-fold-{i}").into()), editing, window, cx);
            if fold.visible() {
                list = list.child(fold.wrap(4.0, self.task_editor(i, w, n, duplicate, problem, kept_note, t, window, cx)));
            }
        }
        if workflows.is_empty() {
            list = list.child(div().p_4().text_sm().text_color(t.text_muted).child(tr("No hotkeys yet. Add one, or Reset to get the default ones back.")));
        }

        let table = card(None, t)
            .child(self.hotkey_toolbar(sel, n, t, cx))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_1()
                    .pt_2()
                    .text_xs()
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(t.text_muted)
                    .child(div().flex_1().child(tr("TASK")))
                    .child(div().w(px(HOTKEY_W + 36.0 + 8.0 + 8.0)).child(tr("HOTKEY"))),
            )
            .child(list);

        let intro = if synced {
            trf!(
                "Global shortcuts: {backend}. Captare's shortcuts are also listed in System Settings → Keyboard → Shortcuts under Captare: a key changed in either place changes in both. Each workflow can also run as `captare workflow:<name>`.",
                backend
            )
        } else if cfg!(target_os = "linux") {
            trf!(
                "Global shortcuts: {backend}. On Wayland the desktop owns shortcuts: Captare registers these through the GlobalShortcuts portal, and you can change them in your desktop's shortcut settings. Each workflow can also run as `captare workflow:<name>`.",
                backend
            )
        } else {
            trf!("Global shortcuts: {backend}. Click a hotkey, then press the keys; Esc cancels and Backspace removes it. Each workflow can also run as `captare workflow:<name>`.", backend)
        };
        div()
            .flex()
            .flex_col()
            .gap_3()
            .when_some(crate::debug_hooks::parse::<f32>(crate::debug_hooks::PAGE_OFFSET), |d, y| d.mt(px(-y)))
            .child(heading(tr("Hotkeys & Workflows"), t))
            .child(muted(intro, t))
            .when(!off, |d| {
                d.child(
                    card(None, t).child(row(
                        tr("Enable Hotkeys"),
                        Some(tr("Pause all shortcuts without removing them (also in the tray menu)")),
                        switch("hk-enabled", general.hotkeys_enabled, t).on_click(|_, _, cx| {
                            let on = !AppState::config(cx).general.hotkeys_enabled;
                            crate::app::set_hotkeys_enabled(on, cx);
                            cx.refresh_windows();
                        }),
                        t,
                    )),
                )
            })
            .child(table)
            // Through the portal each registration may show a dialog: applied on request.
            .when(portal || synced, |d| {
                d.child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap_2()
                        .when(portal, |d| d.child(button("apply-hk", tr("Apply Shortcuts"), if pending { ButtonKind::Primary } else { ButtonKind::Normal }, t).on_click(|_, _, cx| {
                            crate::app::report_save(&AppState::config(cx).save(), cx);
                            crate::app::start_hotkeys(cx);
                            crate::pipeline::notify_text(tr("Shortcuts updated"), "", cx);
                            cx.refresh_windows();
                        })))
                        .child(button("configure-hk", tr("Desktop Shortcut Settings…"), ButtonKind::Normal, t).on_click(|_, _, cx| {
                            let Some(h) = AppState::get(cx).hotkeys.clone() else { return };
                            cx.spawn(async move |cx| {
                                if let Err(e) = cx.background_spawn(async move { h.configure() }).await {
                                    cx.update(|cx| crate::pipeline::error(tr("Cannot open the desktop's shortcut settings"), &e, cx));
                                }
                            })
                            .detach();
                        }))
                        .when(pending, |d| d.child(div().text_xs().text_color(t.text_muted).child(tr("Shortcut changes are not applied yet")))),
                )
            })
            // Binding the keys in the desktop's own config is a Linux matter.
            // (not needed where Plasma keeps the keys in System Settings already).
            .when(cfg!(target_os = "linux") && !synced, |d| d.child(self.shortcut_helper(t, window, cx)))
    }

    /// Add · Remove · Edit task… · Duplicate · ↑ · ↓ … Reset…
    fn hotkey_toolbar(&self, sel: Option<usize>, n: usize, t: &Theme, cx: &mut Context<Self>) -> gpui::Div {
        let tool = |id: &'static str, icon_name: &'static str, label: &'static str, enabled: bool| {
            icon_text_button(id, icon_name, label, ButtonKind::Normal, t).when(!enabled, |b| b.opacity(0.4).cursor_default())
        };
        let icon_tool = |id: &'static str, icon_name: &'static str, tip: &'static str, enabled: bool| {
            bare_icon_button(icon_name, ElementId::Name(id.into()), t).tooltip(tooltip_text(tip)).when(!enabled, |b| b.opacity(0.4).cursor_default())
        };
        let has = sel.is_some();
        let up = sel.is_some_and(|i| i > 0);
        let down = sel.is_some_and(|i| i + 1 < n);
        let reset_label = if self.hk.reset_confirm { tr("Click Again to Reset") } else { tr("Reset…") };
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_2()
            .child(tool("hk-add", "plus", tr("Add"), true).on_click(cx.listener(|mw, ev: &gpui::ClickEvent, window, cx| {
                mw.hk.reset_confirm = false;
                mw.menu.show(MenuKey::HotkeyTask(None), Anchor::Point(ev.position()));
                mw.focus.focus(window, cx);
                cx.notify();
            })))
            .child(tool("hk-remove", "trash", tr("Remove"), has).when(has, |b| {
                b.on_click(cx.listener(move |mw, _, _, cx| {
                    let Some(i) = mw.hk.selected else { return };
                    mw.cancel_recording(cx);
                    AppState::update_config(cx, |c| {
                        if i < c.workflows.len() {
                            c.workflows.remove(i);
                        }
                    });
                    mw.hk.editing = None;
                    mw.hk.selected = if n > 1 { Some(i.min(n - 2)) } else { None };
                    shortcuts_changed(cx);
                }))
            }))
            .child(tool("hk-edit", "settings", tr("Edit Task…"), has).when(has, |b| {
                b.on_click(cx.listener(|mw, _, _, cx| {
                    mw.hk.editing = if mw.hk.editing == mw.hk.selected { None } else { mw.hk.selected };
                    cx.notify();
                }))
            }))
            .child(tool("hk-duplicate", "copy", tr("Duplicate"), has).when(has, |b| {
                b.on_click(cx.listener(|mw, _, _, cx| {
                    let Some(i) = mw.hk.selected else { return };
                    mw.cancel_recording(cx);
                    AppState::update_config(cx, |c| {
                        if let Some(w) = c.workflows.get(i).cloned() {
                            let mut copy = w;
                            copy.name = unique_name(&copy.name, c.workflows.iter().map(|w| w.name.as_str()));
                            // Two rows with the same keys would fight over them.
                            copy.shortcut = None;
                            c.workflows.insert(i + 1, copy);
                        }
                    });
                    mw.hk.selected = Some(i + 1);
                    mw.hk.editing = None;
                    shortcuts_changed(cx);
                }))
            }))
            .child(icon_tool("hk-up", "chevron-up", tr("Move Up"), up).when(up, |b| {
                b.on_click(cx.listener(|mw, _, _, cx| {
                    let Some(i) = mw.hk.selected.filter(|&i| i > 0) else { return };
                    mw.cancel_recording(cx);
                    AppState::update_config(cx, |c| {
                        if i < c.workflows.len() {
                            c.workflows.swap(i - 1, i)
                        }
                    });
                    mw.hk.selected = Some(i - 1);
                    mw.hk.editing = mw.hk.editing.map(|e| if e == i { i - 1 } else if e == i - 1 { i } else { e });
                    shortcuts_changed(cx);
                }))
            }))
            .child(icon_tool("hk-down", "chevron-down", tr("Move Down"), down).when(down, |b| {
                b.on_click(cx.listener(|mw, _, _, cx| {
                    let Some(i) = mw.hk.selected else { return };
                    mw.cancel_recording(cx);
                    AppState::update_config(cx, |c| {
                        if i + 1 < c.workflows.len() {
                            c.workflows.swap(i, i + 1)
                        }
                    });
                    mw.hk.selected = Some(i + 1);
                    mw.hk.editing = mw.hk.editing.map(|e| if e == i { i + 1 } else if e == i + 1 { i } else { e });
                    shortcuts_changed(cx);
                }))
            }))
            .child(div().flex_1())
            .child(
                icon_text_button("hk-reset", "undo", reset_label, if self.hk.reset_confirm { ButtonKind::Danger } else { ButtonKind::Normal }, t)
                    .tooltip(tooltip_text(tr("Replace every hotkey with the default ones")))
                    .on_click(cx.listener(|mw, _, _, cx| {
                        if !mw.hk.reset_confirm {
                            mw.hk.reset_confirm = true;
                            cx.notify();
                            return;
                        }
                        mw.cancel_recording(cx);
                        mw.hk = HotkeyUi::default();
                        AppState::update_config(cx, |c| c.workflows = Config::default().workflows);
                        shortcuts_changed(cx);
                    })),
            )
    }

    /// The row's task: its icon and name, opening the task menu.
    fn task_button(&self, i: usize, w: &Workflow, t: &Theme, cx: &mut Context<Self>) -> Stateful<Div> {
        let open = self.menu.open == Some(MenuKey::HotkeyTask(Some(i)));
        // The workflow's own name when it has one, else the task's.
        let task = crate::i18n::action_label(&w.action);
        let label = if w.name.trim().is_empty() || w.name == w.action.label() { task.clone() } else { w.name.clone() };
        button(ElementId::Name(format!("hk-task-{i}").into()), "", if open { ButtonKind::Primary } else { ButtonKind::Normal }, t)
            .flex_1()
            .min_w_0()
            .justify_start()
            .gap_2()
            .child(icon(action_icon(&w.action), if open { t.accent_text } else { t.text_muted }, 18.0))
            // The name keeps its room; the task beside it is shortened first.
            .child(div().flex_1().min_w(px(90.0)).truncate().child(label))
            .when(w.name != w.action.label() && !w.name.trim().is_empty(), |b| b.child(div().flex_shrink(1.0).min_w_0().max_w(px(220.0)).truncate().text_xs().text_color(if open { t.accent_text } else { t.text_muted }).child(task)))
            .child(icon("chevron-down", if open { t.accent_text } else { t.text_muted }, 14.0))
            .on_click(cx.listener(move |mw, ev: &gpui::ClickEvent, window, cx| {
                mw.hk.selected = Some(i);
                mw.hk.reset_confirm = false;
                if mw.menu.open == Some(MenuKey::HotkeyTask(Some(i))) {
                    mw.menu.close();
                } else {
                    mw.menu.show(MenuKey::HotkeyTask(Some(i)), Anchor::Point(ev.position()));
                    mw.focus.focus(window, cx);
                }
                cx.notify();
            }))
    }

    /// The task menu (ShareX's): Upload, Screen capture, Screen record, Tools, Other.
    /// `target`: the row to change, or `None` to add a new one.
    pub(in crate::ui::main_window) fn hotkey_task_menu(&self, target: Option<usize>, cx: &mut Context<Self>) -> Vec<MenuItem> {
        let current = target.and_then(|i| AppState::config(cx).workflows.get(i)).map(|w| w.action.clone());
        let ent = cx.entity();
        action_menu(current.as_ref(), Vec::new(), move |a, cx| ent.update(cx, |mw, cx| mw.set_task(target, a, cx)))
    }

    /// Give row `target` (or a new row) the task `action`.
    fn set_task(&mut self, target: Option<usize>, action: HotkeyAction, cx: &mut Context<Self>) {
        let mut added = None;
        AppState::update_config(cx, |c| added = set_row_task(&mut c.workflows, target, action));
        if added.is_some() {
            self.hk.selected = added;
        }
        self.menu.close();
        shortcuts_changed(cx);
    }

    /// The row's hotkey: its keys, or "None"; click to record new ones.
    fn hotkey_button(&self, i: usize, shortcut: Option<&str>, t: &Theme, cx: &mut Context<Self>) -> Stateful<Div> {
        let recording = self.hk.recording == Some(i);
        let label: String = if recording {
            tr("Press a key…").into()
        } else {
            match shortcut {
                Some(s) => shortcut_text(s),
                None => tr("None").into(),
            }
        };
        button(ElementId::Name(format!("hk-key-{i}").into()), "", if recording { ButtonKind::Primary } else { ButtonKind::Normal }, t)
            .w(px(HOTKEY_W))
            .flex_none()
            .justify_center()
            .child(div().min_w_0().truncate().when(shortcut.is_none() && !recording, |d| d.text_color(t.text_muted)).child(label))
            .tooltip(tooltip_text(tr("Click, then press the keys. Esc cancels, Backspace removes the hotkey.")))
            .on_click(cx.listener(move |mw, _, window, cx| {
                if mw.hk.recording == Some(i) {
                    mw.finish_recording(None, cx);
                } else {
                    mw.start_recording(i, window, cx);
                }
            }))
    }

    /// Listen for the next key combination for row `i`. Captare's own hotkeys are paused
    /// meanwhile, so pressing one records it instead of running it.
    fn start_recording(&mut self, i: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.hk.recording.is_some() {
            self.finish_recording(None, cx);
        }
        self.hk.recording = Some(i);
        self.hk.selected = Some(i);
        self.hk.reset_confirm = false;
        self.menu.close();
        self.focus.focus(window, cx);
        if let Some(h) = &AppState::get(cx).hotkeys {
            h.set_enabled(false);
        }
        // Windows tells gpui nothing about Print Screen, Pause or Scroll Lock: watch them.
        #[cfg(windows)]
        {
            let _ = captare_capture::pressed_special_key();
            cx.spawn(async move |this, cx| {
                loop {
                    cx.background_executor().timer(std::time::Duration::from_millis(30)).await;
                    let go_on = this.update(cx, |mw, cx| {
                        if mw.hk.recording != Some(i) {
                            return false;
                        }
                        if let Some(keys) = captare_capture::pressed_special_key() {
                            mw.finish_recording(Some(Some(keys)), cx);
                            return false;
                        }
                        true
                    });
                    if !matches!(go_on, Ok(true)) {
                        break;
                    }
                }
            })
            .detach();
        }
        cx.notify();
    }

    /// Stop recording a hotkey without changing it: the page, the window or the focus is
    /// left.
    pub(in crate::ui::main_window) fn cancel_recording(&mut self, cx: &mut Context<Self>) {
        self.finish_recording(None, cx);
    }

    /// Stop recording: `None` cancels, `Some(None)` removes the hotkey, `Some(Some(keys))`
    /// sets it.
    fn finish_recording(&mut self, result: Option<Option<String>>, cx: &mut Context<Self>) {
        let Some(i) = self.hk.recording.take() else { return };
        let enabled = AppState::config(cx).general.hotkeys_enabled;
        if let Some(h) = &AppState::get(cx).hotkeys {
            h.set_enabled(enabled);
        }
        if let Some(keys) = result {
            AppState::update_config(cx, |c| {
                if let Some(w) = c.workflows.get_mut(i) {
                    w.shortcut = keys;
                }
            });
            shortcuts_changed(cx);
        }
        cx.notify();
    }

    /// A key pressed while a hotkey is being recorded. `true` when it was used.
    pub(in crate::ui::main_window) fn record_key(&mut self, ks: &gpui::Keystroke, cx: &mut Context<Self>) -> bool {
        if self.hk.recording.is_none() {
            return false;
        }
        let m = &ks.modifiers;
        let plain = !(m.control || m.alt || m.shift || m.platform);
        match ks.key.as_str() {
            "escape" if plain => self.finish_recording(None, cx),
            "backspace" | "delete" if plain => self.finish_recording(Some(None), cx),
            // A modifier on its own: wait for the key that goes with it.
            "shift" | "control" | "alt" | "platform" | "cmd" | "super" | "win" | "fn" | "function" | "capslock" => {}
            // Alone (or with Shift) it would stop typing in every program: wait for Ctrl,
            // Alt or Win with it.
            key if types_text(key) && !(m.control || m.alt || m.platform) => {}
            key => {
                // Shift with a symbol key comes as the symbol it types ("+" for Shift+=):
                // record the key and Shift, as the hotkey is registered by key.
                let (key, shift) = match symbol_key(key) {
                    Some((base, shifted)) => (base, m.shift || shifted),
                    None => (key.to_string(), m.shift),
                };
                let mut parts: Vec<&str> = Vec::new();
                for (on, name) in [(m.control, "Ctrl"), (m.alt, "Alt"), (shift, "Shift"), (m.platform, "Meta")] {
                    if on {
                        parts.push(name);
                    }
                }
                parts.push(&key);
                match captare_capture::hotkeys::Accelerator::parse(&parts.join("+")) {
                    Ok(acc) => self.finish_recording(Some(Some(acc.to_config())), cx),
                    Err(e) => {
                        log::info!("hotkey recorder: {} can't be a hotkey: {e:#}", parts.join("+"));
                        page_notice(Page::Workflows, trf!("{keys} can't be used as a hotkey. Try another key.", keys = parts.join(" + ")), true, cx);
                    }
                }
            }
        }
        true
    }

    /// The row's details under it (Edit Task…): name, on/off and its own task settings.
    #[allow(clippy::too_many_arguments)]
    fn task_editor(&mut self, i: usize, w: &Workflow, n: usize, duplicate: bool, problem: Option<String>, kept_note: Option<String>, t: &Theme, window: &mut Window, cx: &mut Context<Self>) -> gpui::Div {
        let global_task = AppState::config(cx).task.clone();
        // Field state is keyed by position: include the count so removing a workflow
        // can't leave its text in the next one's fields (and write it back).
        let name = self.bound_text(
            &format!("wf-name-{n}-{i}"),
            w.name.clone(),
            tr("Name"),
            move |c, v| {
                if let Some(w) = c.workflows.get_mut(i) {
                    w.name = v;
                }
            },
            window,
            cx,
        );
        let overrides = self.workflow_overrides(i, n, w, &global_task, t, window, cx);
        div()
            .ml(px(12.0))
            .mb_2()
            .pl_3()
            .border_l_2()
            .border_color(t.accent)
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_3()
                    .child(div().text_sm().child(tr("Name")))
                    .child(div().w(px(260.0)).child(name))
                    .child(div().flex_1())
                    .child(div().text_sm().child(tr("Enabled")))
                    .child(switch(ElementId::Name(format!("wf-en-{i}").into()), w.enabled, t).on_click(move |_, _, cx| {
                        AppState::update_config(cx, |c| {
                            if let Some(w) = c.workflows.get_mut(i) {
                                w.enabled = !w.enabled;
                            }
                        });
                        shortcuts_changed(cx);
                    })),
            )
            .when(duplicate, |d| d.child(div().text_xs().text_color(t.danger).child(tr("Another workflow has this name: shortcuts and `workflow:<name>` run the first one."))))
            .children(problem.map(|p| div().min_w_0().text_xs().text_color(t.danger).child(p)))
            .children(kept_note.map(|n| div().min_w_0().text_xs().text_color(t.warning).child(n)))
            .child(overrides)
    }

    /// "Set up shortcuts in your desktop": the lines that bind the workflows' keys to
    /// `captare …` commands in the desktop's own config, for desktops where Captare
    /// can't register shortcuts (wlroots compositors, niri, COSMIC, keys taken on X11)
    /// or for users who prefer their desktop's settings. Captare never writes them.
    fn shortcut_helper(&self, t: &Theme, window: &mut Window, cx: &mut Context<Self>) -> gpui::Div {
        use captare_capture::hotkeys::snippets::{self, Target};
        let cfg = AppState::config(cx);
        let desktop = captare_capture::services::current();
        let wayland = captare_capture::services::wayland();
        let off = cfg.general.hotkey_backend == captare_core::config::HotkeyBackend::None;
        let error = crate::app::hotkey_error().filter(|_| !off && AppState::get(cx).hotkeys.is_none());
        let taken = if AppState::get(cx).hotkeys.as_ref().map(|h| h.backend_name()) == Some("x11") { captare_capture::hotkeys::unavailable_keys() } else { Vec::new() };
        let hyprland = desktop == captare_capture::Desktop::Hyprland;
        let reason: Option<String> = if let Some(e) = &error {
            use crate::app::HotkeyError;
            Some(match e {
                HotkeyError::NoPortal => trf!("{desktop} doesn't let apps register global shortcuts. Add the lines below to your {desktop} configuration.", desktop = desktop.name()),
                HotkeyError::Other(e) if wayland => {
                    trf!("{desktop} doesn't let apps register global shortcuts ({error}). Add these lines to its configuration to run your workflows; Captare never changes it itself.", desktop = desktop.name(), error = e)
                }
                HotkeyError::Other(e) => trf!("Global shortcuts couldn't be registered ({error}). You can bind the keys in your desktop's settings with these lines instead.", error = e),
            })
        } else if !taken.is_empty() {
            Some(trf!("Already taken by another program: {keys}. Free them in your desktop's shortcut settings, or bind them there with these lines.", keys = taken.join(", ")))
        } else if hyprland {
            // hyprland.lua on current Hyprland, hyprland.conf before its Lua config.
            let file = Target::Hyprland.for_this_system().file().unwrap_or_default().trim_start_matches("~/.config/hypr/");
            Some(trf!("Hyprland's portal registers shortcuts without assigning keys: bind them in {file} with these lines.", file))
        } else if off {
            Some(tr("Captare's own shortcuts are off. To bind the keys in your desktop instead, use these lines.").to_string())
        } else {
            None
        };
        let (picked, expanded) = HELPER.lock().map(|g| *g).unwrap_or((None, None));
        let detected = Target::for_desktop(desktop, wayland).map(Target::for_this_system);
        let target = picked.or(detected).unwrap_or(if wayland { Target::Sway } else { Target::Sxhkd });
        // Open by default when there's a reason to bind keys in the desktop; either way
        // the button toggles it.
        let open = expanded.unwrap_or(reason.is_some());
        let warn = error.is_some() || !taken.is_empty();
        let toggle = button("hk-helper-toggle", if open { tr("Hide Config Lines") } else { tr("Show Config Lines") }, ButtonKind::Normal, t).on_click(cx.listener(move |_, _, _, cx| {
            if let Ok(mut g) = HELPER.lock() {
                g.1 = Some(!open);
            }
            cx.notify();
        }));
        let intro = match reason {
            Some(r) => div().text_sm().text_color(if warn { t.warning } else { t.text_muted }).child(r),
            None => div().text_sm().text_color(t.text_muted).child(tr("Prefer your desktop's own shortcut settings? Captare can show the lines that bind these keys there.")),
        };
        let card = card(Some(tr("Set Up Shortcuts in Your Desktop")), t).child(div().flex().flex_wrap().items_center().gap_3().child(intro.flex_1().min_w(px(200.0))).child(toggle));
        let fold = motion::fold("hk-helper-fold", open, window, cx);
        if !fold.visible() {
            return card;
        }
        let mut chips = div().flex().flex_wrap().gap_1();
        for &tg in Target::ALL {
            chips = chips.child(
                button(ElementId::Name(format!("hk-target-{tg:?}").into()), tg.name(), if tg == target { ButtonKind::Primary } else { ButtonKind::Ghost }, t).on_click(cx.listener(move |_, _, _, cx| {
                    if let Ok(mut g) = HELPER.lock() {
                        g.0 = Some(tg);
                    }
                    cx.notify();
                })),
            );
        }
        let (binds, example) = helper_binds(&AppState::config(cx).workflows, &crate::ui::autostart::command_name());
        let text = snippets::render(target, &binds);
        let place = match target.file() {
            Some(file) => trf!("Add to {file}", file),
            None => tr("Run in a terminal:").to_string(),
        };
        let lines = div()
            .flex()
            .flex_col()
            .gap_1()
            .child(chips)
            .when(detected == Some(target), |d| d.child(div().text_xs().text_color(t.text_muted).child(trf!("Detected: {desktop}", desktop = desktop.name()))))
            .when(example, |d| d.child(div().text_xs().text_color(t.text_muted).child(tr("No enabled workflow has a shortcut yet; this example binds Print to region capture."))))
            .child(div().text_sm().child(place))
            .child(crate::ui::dialogs::code_block("hk-snippet", text, t))
            .child(div().text_xs().text_color(t.text_muted).child(SharedString::from(target.apply_hint())));
        card.child(fold.wrap(4.0, lines))
    }

    /// "Custom task settings" for one workflow: off uses the global After Capture /
    /// After Upload settings; on gives the workflow its own copy to edit.
    #[allow(clippy::too_many_arguments)]
    fn workflow_overrides(&mut self, i: usize, n: usize, w: &Workflow, global: &captare_core::TaskSettings, t: &Theme, window: &mut Window, cx: &mut Context<Self>) -> gpui::Div {
        let custom = w.task.is_some();
        let seed = global.clone();
        let d = div().flex().flex_col().gap_2().pt_2().child(
            div()
                .flex()
                .items_center()
                .gap_3()
                .child(div().flex_1().min_w_0().text_sm().child(tr("Custom Task Settings")))
                .child(div().flex_1().min_w_0().text_xs().text_color(t.text_muted).child(if custom { tr("This workflow's own tasks") } else { tr("Uses After Capture / After Upload settings") }))
                .child(self.toggle(
                    &format!("wf-custom-{i}"),
                    custom,
                    move |c| {
                        if let Some(w) = c.workflows.get_mut(i) {
                            w.task = if w.task.is_some() { None } else { Some(seed.clone()) };
                        }
                    },
                    t,
                )),
        );
        let fold = motion::fold(ElementId::Name(format!("wf-custom-fold-{i}").into()), custom, window, cx);
        if !fold.visible() {
            return d;
        }
        // While it folds away after being turned off, it shows the global settings.
        let task = w.task.as_ref().unwrap_or(global);
        let chip = |id: String, label: &'static str, on: bool, f: Box<dyn Fn(&mut captare_core::TaskSettings)>| {
            button(ElementId::Name(id.into()), label, if on { ButtonKind::Primary } else { ButtonKind::Normal }, t).on_click(move |_, _, cx| {
                AppState::update_config(cx, |c| {
                    if let Some(ts) = c.workflows.get_mut(i).and_then(|w| w.task.as_mut()) {
                        f(ts);
                    }
                });
                cx.refresh_windows();
            })
        };
        let mut ac = div().flex().flex_wrap().gap_1();
        for &task_kind in AfterCaptureTask::all() {
            ac = ac.child(chip(
                format!("wf-{i}-ac-{task_kind:?}"),
                tr(task_kind.label()),
                task.after_capture.contains(&task_kind),
                Box::new(move |ts| crate::tray::toggle_task(&mut ts.after_capture, task_kind)),
            ));
        }
        let mut au = div().flex().flex_wrap().gap_1();
        for &task_kind in AfterUploadTask::all() {
            au = au.child(chip(
                format!("wf-{i}-au-{task_kind:?}"),
                tr(task_kind.label()),
                task.after_upload.contains(&task_kind),
                Box::new(move |ts| {
                    if let Some(p) = ts.after_upload.iter().position(|x| *x == task_kind) {
                        ts.after_upload.remove(p);
                    } else {
                        ts.after_upload.push(task_kind);
                    }
                }),
            ));
        }
        let delay = task.capture_delay;
        let mut delays = div().flex().flex_wrap().gap_1();
        for (secs, label) in [(0.0f32, tr("No delay")), (1.0, tr("1 s")), (3.0, tr("3 s")), (5.0, tr("5 s")), (10.0, tr("10 s"))] {
            delays = delays.child(chip(format!("wf-{i}-delay-{secs}"), label, (delay - secs).abs() < 0.01, Box::new(move |ts| ts.capture_delay = secs)));
        }
        let cursor = task.show_cursor;
        delays = delays.child(chip(format!("wf-{i}-cursor"), tr("Show Cursor"), cursor, Box::new(|ts| ts.show_cursor = !ts.show_cursor)));
        let own = div()
            .flex()
            .flex_col()
            .gap_2()
            .child(div().text_xs().text_color(t.text_muted).child(tr("After capture")))
            .child(ac)
            .child(div().text_xs().text_color(t.text_muted).child(tr("After upload")))
            .child(au)
            .child(div().text_xs().text_color(t.text_muted).child(tr("Capture")))
            .child(delays);
        let task = task.clone();
        d.child(fold.wrap(8.0, own.child(self.workflow_more(i, n, &task, t, window, cx))))
    }

    /// The rest of a workflow's own settings: destinations, file names, folder, effects,
    /// link format, and the groups that follow the global settings until switched on
    /// (image, capture, upload, notifications), as ShareX's per-workflow overrides.
    #[allow(clippy::too_many_arguments)]
    fn workflow_more(&mut self, i: usize, n: usize, task: &captare_core::TaskSettings, t: &Theme, window: &mut Window, cx: &mut Context<Self>) -> gpui::Div {
        use captare_core::task::{CaptureOverride, GeneralOverride, ImageOverride, UploadOverride};
        let wi = i as u16;
        let label = |s: &'static str| div().text_xs().text_color(t.text_muted).child(s);
        let line = |name: &'static str, control: gpui::AnyElement| div().flex().items_center().gap_3().min_h(px(30.0)).child(div().w(px(170.0)).flex_none().text_sm().child(name)).child(div().flex_1().min_w_0().child(control));
        let set = move |f: Box<dyn Fn(&mut captare_core::TaskSettings)>| {
            move |cx: &mut App| {
                AppState::update_config(cx, |c| {
                    if let Some(ts) = c.workflows.get_mut(i).and_then(|w| w.task.as_mut()) {
                        f(ts);
                    }
                });
                cx.refresh_windows();
            }
        };
        let sw = |id: String, on: bool, f: Box<dyn Fn(&mut captare_core::TaskSettings)>| {
            let go = set(f);
            switch(ElementId::Name(id.into()), on, t).on_click(move |_, _, cx| go(cx)).into_any_element()
        };
        let registry = AppState::get(cx).registry.clone();
        let dest_name = |id: &str| registry.get(id).map(|u| u.name()).unwrap_or_else(|| id.to_string());
        let mut d = div().flex().flex_col().gap_1().pt_2();

        // Destinations.
        d = d.child(label(tr("Destinations")));
        for (k, name, id) in [
            (0u8, tr("Images"), &task.image_destination),
            (1, tr("Text"), &task.text_destination),
            (2, tr("Files"), &task.file_destination),
            (3, tr("URL Shortener"), &task.url_shortener),
        ] {
            d = d.child(line(name, self.choice_picker(ChoiceMenu::WorkflowDest(wi, k), dest_name(id), t, cx).into_any_element()));
        }
        let effects = preset_in_use(AppState::config(cx), task).unwrap_or_else(|| tr("None").to_string());
        d = d.child(line(tr("Image Effects"), self.choice_picker(ChoiceMenu::WorkflowEffects(wi), effects, t, cx).into_any_element()));
        // Fallbacks: tried in order when the upload to the destination above fails.
        d = d.child(label(tr("Fallbacks When an Upload Fails")));
        for (k, name, list) in [
            (0u8, tr("Images"), &task.fallbacks.image),
            (1, tr("Text"), &task.fallbacks.text),
            (2, tr("Files"), &task.fallbacks.file),
            (3, tr("URL Shortener"), &task.fallbacks.url),
        ] {
            let shown = if list.is_empty() { tr("None").to_string() } else { list.iter().map(|f| dest_name(f)).collect::<Vec<_>>().join(", ") };
            d = d.child(line(name, self.choice_picker(ChoiceMenu::WorkflowFallback(wi, k), shown, t, cx).into_any_element()));
        }

        // File names and folder.
        d = d.child(label(tr("Files")));
        let sub = self.bound_text(&format!("wf-sub-{n}-{i}"), task.subfolder_template.clone(), "%y-%mo", move |c, v| {
            if let Some(ts) = c.workflows.get_mut(i).and_then(|w| w.task.as_mut()) {
                ts.subfolder_template = v;
            }
        }, window, cx);
        let file = self.bound_text(&format!("wf-file-{n}-{i}"), task.filename_template.clone(), captare_core::task::DEFAULT_FILENAME_TEMPLATE, move |c, v| {
            if let Some(ts) = c.workflows.get_mut(i).and_then(|w| w.task.as_mut()) {
                ts.filename_template = v;
            }
        }, window, cx);
        d = d.child(line(tr("Subfolder"), sub)).child(line(tr("File Name"), file));
        let own_dir = task.screenshots_dir.is_some();
        let global_dir = AppState::config(cx).output.screenshots_dir.clone();
        d = d.child(line(
            tr("Own Screenshots Folder"),
            sw(format!("wf-{i}-dir"), own_dir, Box::new(move |ts| ts.screenshots_dir = if ts.screenshots_dir.is_some() { None } else { Some(global_dir.clone()) })),
        ));
        if let Some(dir) = &task.screenshots_dir {
            let f = self.bound_text(&format!("wf-dir-{n}-{i}"), dir.display().to_string(), "", move |c, v| {
                if let Some(ts) = c.workflows.get_mut(i).and_then(|w| w.task.as_mut()) {
                    ts.screenshots_dir = Some(captare_core::fsutil::expand_home(v.trim()));
                }
            }, window, cx);
            d = d.child(line(tr("Folder"), f));
        }

        // Link format.
        d = d.child(label(tr("After upload")));
        let copy = self.bound_text(&format!("wf-copyfmt-{n}-{i}"), task.output.clipboard_format.clone(), "$result", move |c, v| {
            if let Some(ts) = c.workflows.get_mut(i).and_then(|w| w.task.as_mut()) {
                ts.output.clipboard_format = v;
            }
        }, window, cx);
        d = d.child(line(tr("Copied to the Clipboard"), copy)).child(line(
            tr("Force HTTPS"),
            sw(format!("wf-{i}-https"), task.output.force_https, Box::new(|ts| ts.output.force_https = !ts.output.force_https)),
        ));

        // Groups that follow the global settings until switched on.
        // What each group starts from when switched on: the global settings, read here rather
        // than cloning the whole Config for every card on every render.
        let (img_seed, cap_seed, up_seed, gen_seed) = {
            let c = AppState::config(cx);
            (
                ImageOverride::from(&c.output),
                CaptureOverride::from(&c.capture),
                UploadOverride::from(&c.upload),
                GeneralOverride { show_notifications: c.general.show_notifications, play_sounds: c.general.play_sounds },
            )
        };
        let group = |id: String, title: &'static str, on: bool, f: Box<dyn Fn(&mut captare_core::TaskSettings)>| {
            div()
                .flex()
                .items_center()
                .gap_3()
                .pt_2()
                .child(div().flex_1().min_w_0().text_sm().font_weight(gpui::FontWeight::SEMIBOLD).child(title))
                .child(div().text_xs().text_color(t.text_muted).child(if on { tr("Own settings") } else { tr("Same as the global settings") }))
                .child(sw(id, on, f))
        };
        let img = task.image.clone();
        d = d.child(group(format!("wf-{i}-img"), tr("Image File"), img.is_some(), Box::new(move |ts| ts.image = if ts.image.is_some() { None } else { Some(img_seed.clone()) })));
        if let Some(im) = img {
            let fmt = segmented(
                &format!("wf-{i}-fmt"),
                &[(ImageFormat::Png, "PNG"), (ImageFormat::Jpeg, "JPEG"), (ImageFormat::Webp, "WebP"), (ImageFormat::Bmp, "BMP"), (ImageFormat::Tiff, "TIFF"), (ImageFormat::Gif, "GIF")],
                &im.format,
                move |v, cx| set(Box::new(move |ts| {
                    if let Some(x) = ts.image.as_mut() {
                        x.format = v;
                    }
                }))(cx),
                t,
            );
            d = d.child(line(tr("Format"), fmt.into_any_element()));
            if im.format == ImageFormat::Jpeg || im.large_image_format == ImageFormat::Jpeg {
                let q = stepper(&format!("wf-{i}-q"), format!("{}", im.jpeg_quality), 44.0, false, t, cx, move |_, dir, shift, cx| {
                    AppState::update_config(cx, |c| {
                        if let Some(x) = c.workflows.get_mut(i).and_then(|w| w.task.as_mut()).and_then(|ts| ts.image.as_mut()) {
                            x.jpeg_quality = (x.jpeg_quality as i64 + dir * if shift { 10 } else { 5 }).clamp(1, 100) as u8;
                        }
                    });
                    cx.notify();
                });
                d = d.child(line(tr("JPEG Quality"), q.into_any_element()));
            }
            d = d.child(line(
                tr("Remove Private Metadata"),
                sw(format!("wf-{i}-meta"), im.strip_metadata, Box::new(|ts| {
                    if let Some(x) = ts.image.as_mut() {
                        x.strip_metadata = !x.strip_metadata;
                    }
                })),
            ));
        }

        let cap = task.capture.clone();
        d = d.child(group(format!("wf-{i}-cap"), tr("Capture"), cap.is_some(), Box::new(move |ts| ts.capture = if ts.capture.is_some() { None } else { Some(cap_seed.clone()) })));
        if let Some(k) = cap {
            type F = fn(&mut CaptureOverride) -> &mut bool;
            let rows: [(&'static str, bool, F); 4] = [
                (tr("Window Borders"), k.window_decorations, |x| &mut x.window_decorations),
                (tr("Window Shadow"), k.window_shadow, |x| &mut x.window_shadow),
                (tr("Shutter Sound"), k.play_shutter_sound, |x| &mut x.play_shutter_sound),
                (tr("Capture Animation"), k.capture_animation, |x| &mut x.capture_animation),
            ];
            for (j, (name, on, field)) in rows.into_iter().enumerate() {
                d = d.child(line(
                    name,
                    sw(format!("wf-{i}-cap-{j}"), on, Box::new(move |ts| {
                        if let Some(x) = ts.capture.as_mut() {
                            let b = field(x);
                            *b = !*b;
                        }
                    })),
                ));
            }
        }

        let up = task.upload.clone();
        d = d.child(group(format!("wf-{i}-up"), tr("Upload"), up.is_some(), Box::new(move |ts| ts.upload = if ts.upload.is_some() { None } else { Some(up_seed.clone()) })));
        if let Some(u) = up {
            type F = fn(&mut UploadOverride) -> &mut bool;
            let rows: [(&'static str, bool, F); 3] = [
                (tr("Random File Names"), u.random_file_name, |x| &mut x.random_file_name),
                (tr("Clipboard Text as a File"), u.clipboard_text_as_file, |x| &mut x.clipboard_text_as_file),
                (tr("Shorten Copied Links"), u.shorten_clipboard_urls, |x| &mut x.shorten_clipboard_urls),
            ];
            for (j, (name, on, field)) in rows.into_iter().enumerate() {
                d = d.child(line(
                    name,
                    sw(format!("wf-{i}-up-{j}"), on, Box::new(move |ts| {
                        if let Some(x) = ts.upload.as_mut() {
                            let b = field(x);
                            *b = !*b;
                        }
                    })),
                ));
            }
        }

        let gs = task.general.clone();
        d = d.child(group(format!("wf-{i}-gen"), tr("Notifications and Sounds"), gs.is_some(), Box::new(move |ts| ts.general = if ts.general.is_some() { None } else { Some(gen_seed.clone()) })));
        if let Some(g) = gs {
            d = d
                .child(line(
                    tr("Notifications"),
                    sw(format!("wf-{i}-gen-0"), g.show_notifications, Box::new(|ts| {
                        if let Some(x) = ts.general.as_mut() {
                            x.show_notifications = !x.show_notifications;
                        }
                    })),
                ))
                .child(line(
                    tr("Sounds"),
                    sw(format!("wf-{i}-gen-1"), g.play_sounds, Box::new(|ts| {
                        if let Some(x) = ts.general.as_mut() {
                            x.play_sounds = !x.play_sounds;
                        }
                    })),
                ));
        }
        d
    }

    /// Items of a workflow's destination and effects drop-downs.
    pub(in crate::ui::main_window) fn workflow_choice_menu(&self, which: ChoiceMenu, cx: &mut Context<Self>) -> Vec<MenuItem> {
        let c = AppState::config(cx);
        let edit = move |i: u16, f: Box<dyn Fn(&mut captare_core::TaskSettings)>| {
            move |_: &mut Window, cx: &mut App| {
                AppState::update_config(cx, |c| {
                    if let Some(ts) = c.workflows.get_mut(i as usize).and_then(|w| w.task.as_mut()) {
                        f(ts);
                    }
                });
                cx.refresh_windows();
            }
        };
        match which {
            ChoiceMenu::WorkflowDest(i, k) => {
                let Some(ts) = c.workflows.get(i as usize).and_then(|w| w.task.as_ref()) else { return vec![] };
                let kind = [DataKind::Image, DataKind::Text, DataKind::File, DataKind::Url][k.min(3) as usize];
                let current = match k {
                    0 => &ts.image_destination,
                    1 => &ts.text_destination,
                    2 => &ts.file_destination,
                    _ => &ts.url_shortener,
                }
                .clone();
                let secrets = AppState::get(cx).secrets.clone();
                AppState::get(cx)
                    .registry
                    .list(kind)
                    .into_iter()
                    .map(|u| {
                        let id = u.id();
                        let ready = u.is_configured(&c.uploader_options(&id), &secrets);
                        let name = if ready { u.name() } else { trf!("{name} (not set up)", name = u.name()) };
                        let checked = current == id;
                        MenuItem::action(name, edit(i, Box::new(move |ts| {
                            let v = id.clone();
                            match k {
                                0 => ts.image_destination = v,
                                1 => ts.text_destination = v,
                                2 => ts.file_destination = v,
                                _ => ts.url_shortener = v,
                            }
                        })))
                        .checked(checked)
                    })
                    .collect()
            }
            ChoiceMenu::WorkflowFallback(i, k) => {
                let Some(ts) = c.workflows.get(i as usize).and_then(|w| w.task.as_ref()) else { return vec![] };
                let kind = [DataKind::Image, DataKind::Text, DataKind::File, DataKind::Url][k.min(3) as usize];
                let main = crate::headless::destination(ts, kind);
                let list = crate::headless::fallbacks(ts, kind).to_vec();
                let secrets = AppState::get(cx).secrets.clone();
                let mut items: Vec<MenuItem> = AppState::get(cx)
                    .registry
                    .list(kind)
                    .into_iter()
                    .filter(|u| {
                        let id = u.id();
                        // Only set-up destinations can stand in; ones already chosen stay listed to untick.
                        id != main && (list.contains(&id) || u.is_configured(&c.uploader_options(&id), &secrets))
                    })
                    .map(|u| {
                        let id = u.id();
                        let pos = list.iter().position(|f| *f == id);
                        let name = match pos {
                            Some(p) => trf!("{name} (fallback {n})", name = u.name(), n = p + 1),
                            None => u.name(),
                        };
                        MenuItem::action(name, edit(i, Box::new(move |ts| {
                            let l = match k {
                                0 => &mut ts.fallbacks.image,
                                1 => &mut ts.fallbacks.text,
                                2 => &mut ts.fallbacks.file,
                                _ => &mut ts.fallbacks.url,
                            };
                            if l.contains(&id) {
                                l.retain(|d| *d != id);
                            } else {
                                l.push(id.clone());
                            }
                        })))
                        .checked(pos.is_some())
                    })
                    .collect();
                if !list.is_empty() {
                    items.insert(0, MenuItem::action(tr("No Fallbacks"), edit(i, Box::new(move |ts| {
                        match k {
                            0 => ts.fallbacks.image.clear(),
                            1 => ts.fallbacks.text.clear(),
                            2 => ts.fallbacks.file.clear(),
                            _ => ts.fallbacks.url.clear(),
                        }
                    }))));
                }
                items
            }
            ChoiceMenu::WorkflowEffects(i) => {
                let current = c.workflows.get(i as usize).and_then(|w| w.task.as_ref()).and_then(|ts| preset_in_use(c, ts));
                c.effect_presets
                    .iter()
                    .map(|p| {
                        let name = p.name.clone();
                        let checked = current.as_deref() == Some(name.as_str());
                        MenuItem::action(name.clone(), edit(i, Box::new(move |ts| ts.effects_preset = Some(name.clone())))).checked(checked)
                    })
                    .collect()
            }
            _ => vec![],
        }
    }
}

/// Give row `target` the task `action`; a new row when there is none (any more). Returns
/// the new row's position.
fn set_row_task(workflows: &mut Vec<Workflow>, target: Option<usize>, action: HotkeyAction) -> Option<usize> {
    let Some((i, w)) = target.and_then(|i| Some((i, workflows.get_mut(i)?))) else {
        let mut w = Workflow::new(action, None);
        w.name = unique_name(&w.name, workflows.iter().map(|w| w.name.as_str()));
        workflows.push(w);
        return Some(workflows.len() - 1);
    };
    // A name that just said what the task was follows the new task.
    if w.name.trim().is_empty() || w.name == w.action.label() {
        w.name = action.label();
    }
    w.action = action;
    // Renaming may have made two rows share a name: number this one.
    let name = w.name.clone();
    let others: Vec<String> = workflows.iter().enumerate().filter(|(j, _)| *j != i).map(|(_, w)| w.name.clone()).collect();
    if let Some(w) = workflows.get_mut(i) {
        w.name = unique_name(&name, others.iter().map(String::as_str));
    }
    None
}

/// The image effects preset that "Add Image Effects" uses for `task` (the first one unless
/// another is chosen, as in the pipeline).
fn preset_in_use(c: &Config, task: &captare_core::TaskSettings) -> Option<String> {
    task.effects_preset.as_deref().and_then(|n| c.effect_preset(n)).or(c.effect_presets.first()).map(|p| p.name.clone())
}

/// Width of the hotkey buttons.
const HOTKEY_W: f32 = 200.0;

/// The icon at a row's end: a green check when the hotkey works, a dashed circle when
/// there is none, a red cross when it can't work, a grey check when it is fine but not
/// registered right now. The tooltip says which.
fn status_icon(i: usize, status: &Status, t: &Theme) -> Stateful<Div> {
    let (color, mark, tip): (Rgba, Option<&'static str>, String) = match status {
        Status::Active => (t.success, Some("check"), tr("Registered").to_string()),
        Status::Unset(why) => (t.text_muted, None, (*why).to_string()),
        Status::Problem(why) => (t.danger, Some("close"), why.clone()),
        Status::Idle(why) => (t.text_muted, Some("check"), (*why).to_string()),
    };
    let circle = div().size(px(22.0)).rounded_full().border_2().border_color(color).flex().items_center().justify_center();
    let circle = match mark {
        Some(m) => circle.child(icon(m, color, 13.0)),
        None => circle.border_dashed(),
    };
    div().id(ElementId::Name(format!("hk-status-{i}").into())).flex_none().w(px(28.0)).flex().justify_center().child(circle).tooltip(text_tooltip(tip))
}

/// The helper's picked format (`None`: the detected one) and whether it is expanded
/// (`None`: open only when the desktop needs the lines).
static HELPER: std::sync::Mutex<(Option<captare_capture::hotkeys::snippets::Target>, Option<bool>)> = std::sync::Mutex::new((None, None));

/// The workflows' shortcuts as `captare …` command bindings: the plain action when the
/// workflow has no task settings of its own (same result, readable), else
/// `workflow:<name>`. With no shortcut anywhere, an example (and `true`).
fn helper_binds(workflows: &[Workflow], cmd: &str) -> (Vec<captare_capture::hotkeys::snippets::Bind>, bool) {
    use captare_capture::hotkeys::Accelerator;
    use captare_capture::hotkeys::snippets::Bind;
    let mut out = Vec::new();
    for b in crate::app::hotkey_bindings(workflows) {
        let (Ok(accel), Some(w)) = (Accelerator::parse(&b.accelerator), workflows.iter().find(|w| w.name == b.id)) else { continue };
        let arg = if w.task.is_none() && !matches!(w.action, HotkeyAction::RunWorkflow(_)) { w.action.id() } else { format!("workflow:{}", w.name) };
        out.push(Bind { accel, argv: vec![cmd.to_string(), arg], label: w.name.clone() });
    }
    if out.is_empty() {
        let accel = Accelerator::parse("Print").expect("valid accelerator");
        return (vec![Bind { accel, argv: vec![cmd.to_string(), "region".into()], label: crate::i18n::action_label(&HotkeyAction::Capture(CaptureKind::Region)) }], true);
    }
    (out, false)
}

/// A problem with workflow `i`'s shortcut: it can't be read, or another enabled workflow
/// has the same keys (only one of them would work).
fn shortcut_problem(i: usize, workflows: &[Workflow]) -> Option<String> {
    use captare_capture::hotkeys::Accelerator;
    let w = workflows.get(i)?;
    let s = w.shortcut.as_deref().map(str::trim).filter(|s| !s.is_empty())?;
    let acc = match Accelerator::parse(s) {
        Ok(a) => a,
        Err(e) => return Some(trf!("Not a valid shortcut: {error}. Write it like Ctrl+Shift+4, Alt+Print or Meta+F12.", error = e)),
    };
    if !w.enabled {
        return None;
    }
    let same = |o: &Workflow| o.enabled && o.shortcut.as_deref().and_then(|s| Accelerator::parse(s.trim()).ok()).as_ref() == Some(&acc);
    let (_, other) = workflows.iter().enumerate().find(|(j, o)| *j != i && same(o))?;
    Some(trf!("Same shortcut as \"{name}\": only one of them will work.", name = other.name))
}

/// `base`, or `base 2`, `base 3`… when that name is taken.
fn unique_name<'a>(base: &str, taken: impl Iterator<Item = &'a str> + Clone) -> String {
    if !taken.clone().any(|n| n == base) {
        return base.to_string();
    }
    (2..).map(|k| format!("{base} {k}")).find(|c| !taken.clone().any(|n| n == c)).unwrap_or_else(|| base.to_string())
}

/// Whether a key is needed for typing: letters, digits, signs, Space, Enter and Tab.
/// The key behind a typed symbol, as an accelerator key name, and whether Shift types it.
/// `None` for keys gpui already names (letters, digits, "f5", "space", ...).
fn symbol_key(key: &str) -> Option<(String, bool)> {
    let mut chars = key.chars();
    let (Some(c), None) = (chars.next(), chars.next()) else { return None };
    if c.is_ascii_alphanumeric() {
        return None;
    }
    #[cfg(windows)]
    if let Some(found) = captare_capture::key_for_symbol(c) {
        return Some(found);
    }
    // US positions, as the hotkey backends name keys.
    let (base, shift) = match c {
        '=' => ("equal", false),
        '+' => ("equal", true),
        '-' => ("minus", false),
        '_' => ("minus", true),
        ',' => ("comma", false),
        '<' => ("comma", true),
        '.' => ("period", false),
        '>' => ("period", true),
        '/' => ("slash", false),
        '?' => ("slash", true),
        '\\' => ("backslash", false),
        '|' => ("backslash", true),
        ';' => ("semicolon", false),
        ':' => ("semicolon", true),
        '\'' => ("apostrophe", false),
        '"' => ("apostrophe", true),
        '`' => ("grave", false),
        '~' => ("grave", true),
        '[' => ("bracketleft", false),
        '{' => ("bracketleft", true),
        ']' => ("bracketright", false),
        '}' => ("bracketright", true),
        '!' => ("1", true),
        '@' => ("2", true),
        '#' => ("3", true),
        '$' => ("4", true),
        '%' => ("5", true),
        '^' => ("6", true),
        '&' => ("7", true),
        '*' => ("8", true),
        '(' => ("9", true),
        ')' => ("0", true),
        _ => return None,
    };
    Some((base.to_string(), shift))
}

fn types_text(key: &str) -> bool {
    key.chars().count() == 1 || matches!(key, "space" | "enter" | "tab")
}

#[cfg(test)]
mod tests {
    #[test]
    fn shifted_symbols_record_their_key_and_shift() {
        let k = super::symbol_key;
        assert_eq!(k("+"), Some(("equal".into(), true)));
        assert_eq!(k("="), Some(("equal".into(), false)));
        assert_eq!(k("?"), Some(("slash".into(), true)));
        assert_eq!(k("["), Some(("bracketleft".into(), false)));
        for named in ["a", "4", "f5", "space", "print"] {
            assert_eq!(k(named), None, "{named}");
        }
    }

    #[test]
    fn keys_needed_for_typing_are_no_hotkeys_alone() {
        assert!(["a", "7", ",", "ç", "space", "enter", "tab"].into_iter().all(super::types_text));
        assert!(!["f1", "f12", "insert", "home", "pause", "printscreen"].into_iter().any(super::types_text));
    }

    use super::{helper_binds, preset_in_use, set_row_task, shortcut_problem, unique_name};
    use captare_core::task::Workflow;
    use captare_core::{CaptureKind, HotkeyAction};

    #[test]
    fn shortcut_problems() {
        let a = Workflow::new(HotkeyAction::Capture(CaptureKind::Region), Some("Ctrl+Print"));
        let b = Workflow::new(HotkeyAction::Ocr, Some("control + print"));
        let mut c = Workflow::new(HotkeyAction::ScreenRecord, Some("Ctrl+Print"));
        c.enabled = false;
        let bad = Workflow::new(HotkeyAction::ScreenColorPicker, Some("Ctrl+A+B"));
        let none = Workflow::new(HotkeyAction::ScreenRecordGif, None);
        let list = [a, b, c, bad, none];
        assert!(shortcut_problem(0, &list).unwrap().contains("Same shortcut as \"Text Capture"), "{:?}", shortcut_problem(0, &list));
        assert!(shortcut_problem(1, &list).unwrap().starts_with("Same shortcut"));
        assert_eq!(shortcut_problem(2, &list), None, "disabled workflows don't conflict");
        assert!(shortcut_problem(3, &list).unwrap().starts_with("Not a valid shortcut"));
        assert_eq!(shortcut_problem(4, &list), None);
    }

    #[test]
    fn helper_commands_follow_the_workflows() {
        let plain = Workflow::new(HotkeyAction::Capture(CaptureKind::Region), Some("Print"));
        let mut custom = Workflow::new(HotkeyAction::Capture(CaptureKind::Fullscreen), Some("Ctrl+Print"));
        custom.name = "Full to S3".into();
        custom.task = Some(captare_core::TaskSettings::default());
        let mut off = Workflow::new(HotkeyAction::Ocr, Some("Alt+O"));
        off.enabled = false;
        let unbound = Workflow::new(HotkeyAction::ScreenRecord, None);
        let (binds, example) = helper_binds(&[plain, custom, off, unbound], "captare");
        assert!(!example);
        let argv: Vec<Vec<String>> = binds.iter().map(|b| b.argv.clone()).collect();
        assert_eq!(argv, vec![vec!["captare".to_string(), "region".into()], vec!["captare".into(), "workflow:Full to S3".into()]]);
        assert_eq!(binds[1].accel.to_portal(), "CTRL+Print");
        let (binds, example) = helper_binds(&[], "/opt/captare");
        assert!(example);
        assert_eq!(binds[0].argv, vec!["/opt/captare".to_string(), "region".into()]);
    }

    #[test]
    fn a_task_chosen_for_a_row_that_is_gone_adds_one() {
        let region = HotkeyAction::Capture(CaptureKind::Region);
        let mut w = vec![Workflow::new(region.clone(), None), Workflow::new(HotkeyAction::Ocr, None)];
        assert_eq!(set_row_task(&mut w, Some(9), HotkeyAction::QrCode), Some(2));
        assert_eq!(w[2].action, HotkeyAction::QrCode);
        // A row that is there changes; one name is not used twice.
        assert_eq!(set_row_task(&mut w, Some(1), region.clone()), None);
        assert_eq!((w.len(), w[1].action.clone(), w[1].name.clone()), (3, region.clone(), format!("{} 2", region.label())));
    }

    #[test]
    fn the_preset_shown_is_the_one_applied() {
        use captare_core::effects::EffectPreset;
        let c = captare_core::Config { effect_presets: ["A", "B"].map(|n| EffectPreset { name: n.into(), effects: vec![] }).into(), ..Default::default() };
        let used = |p: Option<&str>| preset_in_use(&c, &captare_core::TaskSettings { effects_preset: p.map(Into::into), ..Default::default() });
        assert_eq!(used(None).as_deref(), Some("A"));
        assert_eq!(used(Some("B")).as_deref(), Some("B"));
        assert_eq!(used(Some("gone")).as_deref(), Some("A"));
    }

    #[test]
    fn unique_workflow_names() {
        assert_eq!(unique_name("Capture Region", ["Upload"].into_iter()), "Capture Region");
        assert_eq!(unique_name("Capture Region", ["Capture Region", "Capture Region 2"].into_iter()), "Capture Region 3");
    }
}
