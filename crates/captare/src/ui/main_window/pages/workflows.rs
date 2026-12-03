//! Workflows page: hotkey bindings and their task overrides.

use crate::ui::main_window::*;

impl MainWindow {
    pub(in crate::ui::main_window) fn page_workflows(&mut self, t: &Theme, window: &mut Window, cx: &mut Context<Self>) -> gpui::Div {
        let workflows = AppState::config(cx).workflows.clone();
        let general = AppState::config(cx).general.clone();
        let off = general.hotkey_backend == captare_core::config::HotkeyBackend::None;
        let active = AppState::get(cx).hotkeys.as_ref().map(|h| h.backend_name());
        let backend = match active {
            _ if off => tr("Off (turn them on in Settings → General)").to_string(),
            Some(b) => pretty_backend(b),
            None if general.hotkeys_enabled => tr("Not active").into(),
            None => tr("Paused").into(),
        };
        let pending = crate::app::hotkeys_pending(cx);
        // Through the portal the desktop owns the keys: it takes Captare's only as a
        // suggestion the first time, so say where it kept a different one.
        let kept = if active == Some("portal") && !pending { captare_capture::hotkeys::kept_keys(&crate::app::hotkey_bindings(&workflows)) } else { Vec::new() };
        let desktop_name = captare_capture::services::current().name();
        let global_task = AppState::config(cx).task.clone();
        // Field state is keyed by position: include the count so removing a workflow
        // can't leave its text in the next one's fields (and write it back).
        let n = workflows.len();
        let mut list = div().flex().flex_col().gap_2();
        for (i, w) in workflows.iter().enumerate() {
            let duplicate = workflows.iter().filter(|o| o.name == w.name).count() > 1;
            let shortcut = self.bound_text(
                &format!("wf-key-{n}-{i}-{}", w.name),
                w.shortcut.clone().unwrap_or_default(),
                tr("e.g. Ctrl+Shift+4"),
                move |c, v| {
                    if let Some(w) = c.workflows.get_mut(i) {
                        w.shortcut = (!v.trim().is_empty()).then(|| v.trim().to_string());
                    }
                },
                window,
                cx,
            );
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
            let overrides = self.workflow_overrides(i, w, &global_task, t);
            let problem = shortcut_problem(i, &workflows);
            let kept_note = kept.iter().find(|k| k.id == w.name).map(|k| {
                if k.assigned.is_empty() {
                    trf!("{desktop} assigned no key to this shortcut (it may be taken). Set one in Desktop Shortcut Settings…", desktop = desktop_name)
                } else {
                    trf!("{desktop} uses {key} for this shortcut. To change it, use Desktop Shortcut Settings…", desktop = desktop_name, key = k.assigned.clone())
                }
            });
            list = list.child(
                card(None, t).child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap_3()
                        .child(div().w(px(180.0)).flex_none().child(name))
                        .child(div().flex_1().min_w(px(120.0)).truncate().text_sm().text_color(t.text_muted).child(crate::i18n::action_label(&w.action)))
                        .child(div().w(px(170.0)).flex_none().child(shortcut))
                        .child(self.toggle(
                            &format!("wf-en-{i}"),
                            w.enabled,
                            move |c| {
                                if let Some(w) = c.workflows.get_mut(i) {
                                    w.enabled = !w.enabled;
                                }
                            },
                            t,
                        ))
                        .child(icon_button("trash", tr("Remove"), t).on_click(move |_, _, cx| {
                            AppState::update_config(cx, |c| {
                                if i < c.workflows.len() {
                                    c.workflows.remove(i);
                                }
                            });
                            cx.refresh_windows();
                        })),
                )
                .when(duplicate, |d| d.child(div().text_xs().text_color(t.danger).child(tr("Another workflow has this name: shortcuts and `workflow:<name>` run the first one."))))
                .children(problem.map(|p| div().min_w_0().text_xs().text_color(t.danger).child(p)))
                .children(kept_note.map(|n| div().min_w_0().text_xs().text_color(t.warning).child(n)))
                .child(overrides),
            );
        }
        let mut add = div().flex().flex_wrap().gap_2();
        if self.adding_workflow {
            for a in HotkeyAction::all() {
                let a2 = a.clone();
                add = add.child(button(ElementId::Name(format!("add-{}", a.id()).into()), crate::i18n::action_label(&a), ButtonKind::Normal, t).on_click(cx.listener(move |mw, _, _, cx| {
                    let a = a2.clone();
                    AppState::update_config(cx, |c| {
                        let mut w = Workflow::new(a, None);
                        w.name = unique_name(&w.name, c.workflows.iter().map(|w| w.name.as_str()));
                        c.workflows.push(w)
                    });
                    mw.adding_workflow = false;
                    cx.notify();
                })));
            }
        }
        div()
            .flex()
            .flex_col()
            .gap_3()
            .when_some(crate::debug_hooks::parse::<f32>(crate::debug_hooks::PAGE_OFFSET), |d, y| d.mt(px(-y)))
            .child(heading(tr("Hotkeys & Workflows"), t))
            .child(muted(
                trf!(
                    "Global shortcuts: {backend}. On Wayland the desktop owns shortcuts: Captare registers these through the GlobalShortcuts portal, and you can change them in your desktop's shortcut settings. Each workflow can also run as `captare workflow:<name>`.",
                    backend
                ),
                t,
            ))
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
            .child(list)
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(icon_text_button("add-wf", "plus", tr("Add Workflow"), ButtonKind::Normal, t).on_click(cx.listener(|mw, _, _, cx| {
                        mw.adding_workflow = !mw.adding_workflow;
                        cx.notify();
                    })))
                    .child(button("apply-hk", tr("Apply Shortcuts"), if pending { ButtonKind::Primary } else { ButtonKind::Normal }, t).on_click(|_, _, cx| {
                        let _ = AppState::config(cx).save();
                        let g = &AppState::config(cx).general;
                        if g.hotkey_backend == captare_core::config::HotkeyBackend::None {
                            crate::pipeline::notify_text(tr("Global shortcuts are off"), tr("Turn them on in Settings → General."), cx);
                        } else {
                            crate::app::start_hotkeys(cx);
                            crate::pipeline::notify_text(tr("Shortcuts updated"), "", cx);
                        }
                        cx.refresh_windows();
                    }))
                    .when(active == Some("portal"), |d| {
                        d.child(button("configure-hk", tr("Desktop Shortcut Settings…"), ButtonKind::Normal, t).on_click(|_, _, cx| {
                            let Some(h) = AppState::get(cx).hotkeys.clone() else { return };
                            cx.spawn(async move |cx| {
                                if let Err(e) = cx.background_spawn(async move { h.configure() }).await {
                                    cx.update(|cx| crate::pipeline::error(tr("Cannot open the desktop's shortcut settings"), &e, cx));
                                }
                            })
                            .detach();
                        }))
                    })
                    .when(pending, |d| d.child(div().text_xs().text_color(t.text_muted).child(tr("Shortcut changes are not applied yet")))),
            )
            .child(add)
            .child(self.shortcut_helper(t, cx))
    }

    /// "Set up shortcuts in your desktop": the lines that bind the workflows' keys to
    /// `captare …` commands in the desktop's own config, for desktops where Captare
    /// can't register shortcuts (wlroots compositors, niri, COSMIC, keys taken on X11)
    /// or for users who prefer their desktop's settings. Captare never writes them.
    fn shortcut_helper(&self, t: &Theme, cx: &mut Context<Self>) -> gpui::Div {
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
        if !open {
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
        let (binds, example) = helper_binds(&cfg.workflows, &crate::ui::autostart::command_name());
        let text = snippets::render(target, &binds);
        let place = match target.file() {
            Some(file) => trf!("Add to {file}", file),
            None => tr("Run in a terminal:").to_string(),
        };
        card.child(chips)
            .when(detected == Some(target), |d| d.child(div().text_xs().text_color(t.text_muted).child(trf!("Detected: {desktop}", desktop = desktop.name()))))
            .when(example, |d| d.child(div().text_xs().text_color(t.text_muted).child(tr("No enabled workflow has a shortcut yet; this example binds Print to region capture."))))
            .child(div().text_sm().child(place))
            .child(crate::ui::dialogs::code_block("hk-snippet", text, t))
            .child(div().text_xs().text_color(t.text_muted).child(SharedString::from(target.apply_hint())))
    }

    /// "Custom task settings" for one workflow: off uses the global After Capture /
    /// After Upload settings; on gives the workflow its own copy to edit.
    fn workflow_overrides(&self, i: usize, w: &Workflow, global: &captare_core::TaskSettings, t: &Theme) -> gpui::Div {
        let custom = w.task.is_some();
        let seed = global.clone();
        let mut d = div().flex().flex_col().gap_2().pt_2().child(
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
        let Some(task) = w.task.as_ref() else { return d };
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
        let dest = trf!(
            "Destinations: image {image} · text {text} · file {file} (copied from the global settings when enabled)",
            image = task.image_destination,
            text = task.text_destination,
            file = task.file_destination
        );
        d = d
            .child(div().text_xs().text_color(t.text_muted).child(tr("After capture")))
            .child(ac)
            .child(div().text_xs().text_color(t.text_muted).child(tr("After upload")))
            .child(au)
            .child(div().text_xs().text_color(t.text_muted).child(tr("Capture")))
            .child(delays)
            .child(div().min_w_0().text_xs().text_color(t.text_muted).child(crate::ui::tools::breakable(&dest)));
        d
    }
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

#[cfg(test)]
mod tests {
    use super::{helper_binds, shortcut_problem, unique_name};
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
    fn unique_workflow_names() {
        assert_eq!(unique_name("Capture Region", ["Upload"].into_iter()), "Capture Region");
        assert_eq!(unique_name("Capture Region", ["Capture Region", "Capture Region 2"].into_iter()), "Capture Region 3");
    }
}
