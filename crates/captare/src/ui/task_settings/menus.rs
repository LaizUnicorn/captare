//! The drop-down lists of the Task Settings window.

use captare_core::{AfterCaptureTask, TaskSettings};
use captare_core::config::{Device, RegionClick, ToastClickAction, ToastPlacement};
use captare_upload::DataKind;

use super::*;

/// What a drop-down list chooses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Pick {
    /// What the hotkey does.
    Task,
    /// Where notification pop-ups appear.
    Placement,
    /// The pop-up's click action: 0 left, 1 right, 2 middle button.
    Click(u8),
    /// The pop-up's buttons: ticks add or remove.
    Buttons,
    /// The settings the files of the watch folder at this place are uploaded with.
    Watch(usize),
    /// A destination: 0 images, 1 text, 2 files, 3 URL shortener.
    Dest(u8),
    /// The fallback destinations for a kind (same numbering): ticks add or remove.
    Fallback(u8),
    /// The preset of "Add Image Effects".
    Effects,
    /// The preset of "Beautify Image".
    Beautify,
    /// The destination for the file types at this place.
    TypeRoute(usize),
    /// The service of "Share URL".
    Share,
    /// What the quick task at this place does: ticks add or remove.
    Quick(usize),
    /// The frame rate of videos (false) or animations (true).
    Fps(bool),
    /// What a mouse button does in the region selection: right, middle, back, forward.
    RegionClick(u8),
    /// The output whose sound is recorded.
    Speaker,
    Microphone,
    Camera,
}

fn kind_of(k: u8) -> DataKind {
    [DataKind::Image, DataKind::Text, DataKind::File, DataKind::Url][k.min(3) as usize]
}

fn destination(t: &mut TaskSettings, k: u8) -> &mut String {
    match k {
        0 => &mut t.image_destination,
        1 => &mut t.text_destination,
        2 => &mut t.file_destination,
        _ => &mut t.url_shortener,
    }
}

fn fallbacks(t: &mut TaskSettings, k: u8) -> &mut Vec<String> {
    match k {
        0 => &mut t.fallbacks.image,
        1 => &mut t.fallbacks.text,
        2 => &mut t.fallbacks.file,
        _ => &mut t.fallbacks.url,
    }
}

impl TaskWindow {
    fn choice(&self, label: impl Into<SharedString>, on: bool, group: TaskGroup, f: impl Fn(&mut Config) + 'static) -> MenuItem {
        let target = self.target.clone();
        MenuItem::action(label, move |_, cx| target.edit(group, &f, cx)).checked(on)
    }

    pub(super) fn menu_items(&self, which: Pick, cx: &mut Context<Self>) -> Vec<MenuItem> {
        let c = self.target.settings(AppState::config(cx));
        match which {
            Pick::Task => {
                let current = self.target.index(&c).and_then(|i| c.workflows.get(i)).map(|w| w.action.clone());
                let this = cx.weak_entity();
                crate::ui::main_window::action_menu(current.as_ref(), vec![], move |a, cx| {
                    let _ = this.update(cx, |w, cx| w.set_task(a, cx));
                })
            }
            Pick::Placement => [
                ToastPlacement::TopLeft,
                ToastPlacement::TopCenter,
                ToastPlacement::TopRight,
                ToastPlacement::BottomLeft,
                ToastPlacement::BottomCenter,
                ToastPlacement::BottomRight,
            ]
            .into_iter()
            .map(|p| self.choice(crate::ui::toast::placement_label(p), c.notifications.placement == p, TaskGroup::Notifications, move |c| c.notifications.placement = p))
            .collect(),
            Pick::Click(button) => {
                let n = &c.notifications;
                let current = [n.left_click, n.right_click, n.middle_click][button.min(2) as usize];
                ToastClickAction::ALL
                    .into_iter()
                    .map(|a| {
                        self.choice(crate::ui::toast::action_label(a), current == a, TaskGroup::Notifications, move |c| match button {
                            0 => c.notifications.left_click = a,
                            1 => c.notifications.right_click = a,
                            _ => c.notifications.middle_click = a,
                        })
                    })
                    .collect()
            }
            Pick::Buttons => {
                let now = c.notifications.buttons.clone();
                let target = self.target.clone();
                let mut items = vec![MenuItem::action(tr("Automatic"), move |_, cx| target.edit(TaskGroup::Notifications, |c| c.notifications.buttons.clear(), cx)).checked(now.is_empty()), MenuItem::Separator];
                items.extend(ToastClickAction::ALL.into_iter().filter(|a| *a != ToastClickAction::Nothing).map(|a| {
                    self.choice(crate::ui::toast::action_label(a), now.contains(&a), TaskGroup::Notifications, move |c| {
                        let b = &mut c.notifications.buttons;
                        if b.contains(&a) { b.retain(|x| *x != a) } else { b.push(a) }
                    })
                    .keep_open(true)
                }));
                items
            }
            Pick::Watch(i) => {
                let now = c.watch_folders.get(i).and_then(|w| w.workflow.clone());
                let pick = |label: SharedString, to: Option<String>| {
                    let on = now == to;
                    MenuItem::action(label, move |_, cx| {
                        super::actions::watch_edit(cx, |c| {
                            if let Some(w) = c.watch_folders.get_mut(i) {
                                w.workflow = to.clone();
                            }
                        })
                    })
                    .checked(on)
                };
                let mut items = vec![pick(tr("Default Settings").into(), None)];
                items.extend(c.workflows.iter().map(|w| pick(w.name.clone().into(), Some(w.name.clone()))));
                items
            }
            Pick::Dest(k) => {
                let current = crate::headless::destination(&c.task, kind_of(k)).to_string();
                let st = AppState::get(cx);
                st.registry
                    .list(kind_of(k))
                    .into_iter()
                    .map(|u| {
                        let id = u.id();
                        let ready = u.is_configured(&c.uploader_options(&id), &st.secrets);
                        let name = if ready { u.name() } else { trf!("{name} (not set up)", name = u.name()) };
                        self.choice(name, current == id, TaskGroup::Destinations, move |c| crate::command::switch(destination(&mut c.task, k), id.clone()))
                    })
                    .collect()
            }
            Pick::TypeRoute(i) => {
                let current = c.task.by_type.get(i).map(|r| r.destination.clone()).unwrap_or_default();
                let st = AppState::get(cx);
                st.registry
                    .list(DataKind::File)
                    .into_iter()
                    .filter(|u| u.id() == current || u.is_configured(&c.uploader_options(&u.id()), &st.secrets))
                    .map(|u| {
                        let id = u.id();
                        self.choice(u.name(), current == id, TaskGroup::Destinations, move |c| {
                            if let Some(r) = c.task.by_type.get_mut(i) {
                                r.destination = id.clone();
                            }
                        })
                    })
                    .collect()
            }
            Pick::Fallback(k) => {
                let main = crate::headless::destination(&c.task, kind_of(k)).to_string();
                let list = crate::headless::fallbacks(&c.task, kind_of(k)).to_vec();
                let st = AppState::get(cx);
                let mut items: Vec<MenuItem> = st
                    .registry
                    .list(kind_of(k))
                    .into_iter()
                    .filter(|u| {
                        let id = u.id();
                        // Only set-up destinations can stand in; ones already chosen stay listed to untick.
                        id != main && (list.contains(&id) || u.is_configured(&c.uploader_options(&id), &st.secrets))
                    })
                    .map(|u| {
                        let id = u.id();
                        let pos = list.iter().position(|f| *f == id);
                        let name = match pos {
                            Some(p) => trf!("{name} (fallback {n})", name = u.name(), n = p + 1),
                            None => u.name(),
                        };
                        self.choice(name, pos.is_some(), TaskGroup::Destinations, move |c| {
                            let l = fallbacks(&mut c.task, k);
                            if l.contains(&id) {
                                l.retain(|d| *d != id);
                            } else {
                                l.push(id.clone());
                            }
                        })
                    })
                    .collect();
                if !list.is_empty() {
                    let target = self.target.clone();
                    items.insert(0, MenuItem::action(tr("No Fallbacks"), move |_, cx| target.edit(TaskGroup::Destinations, |c| fallbacks(&mut c.task, k).clear(), cx)));
                }
                items
            }
            Pick::Effects => {
                let current = crate::ui::main_window::preset_in_use(&c, &c.task);
                c.effect_presets
                    .iter()
                    .map(|p| {
                        let name = p.name.clone();
                        self.choice(name.clone(), current.as_deref() == Some(name.as_str()), TaskGroup::Effects, move |c| c.task.effects_preset = Some(name.clone()))
                    })
                    .collect()
            }
            Pick::Beautify => c
                .effect_presets
                .iter()
                .map(|p| {
                    let name = p.name.clone();
                    self.choice(name.clone(), c.beautify_preset == name, TaskGroup::Effects, move |c| c.beautify_preset = name.clone())
                })
                .collect(),
            Pick::Quick(i) => {
                let tasks = c.quick_task_presets.get(i).map(|p| p.tasks.clone()).unwrap_or_default();
                AfterCaptureTask::all()
                    .iter()
                    .copied()
                    .filter(|x| crate::ui::task_windows::selectable(*x))
                    .map(|x| {
                        self.choice(tr(x.label()), tasks.contains(&x), TaskGroup::AfterCapture, move |c| {
                            if let Some(p) = c.quick_task_presets.get_mut(i) {
                                crate::tray::toggle_task(&mut p.tasks, x);
                            }
                        })
                        .keep_open(true)
                    })
                    .collect()
            }
            Pick::Fps(gif) => {
                let r = &c.recording;
                let (fixed, monitor) = if gif { (r.gif_fps, r.gif_fps_monitor) } else { (r.fps, r.fps_monitor) };
                let set = move |c: &mut Config, hz: u32, follow: bool| {
                    if gif {
                        (c.recording.gif_fps, c.recording.gif_fps_monitor) = (hz, follow);
                    } else {
                        (c.recording.fps, c.recording.fps_monitor) = (hz, follow);
                    }
                };
                let rates = if gif { super::pages::ANIMATED_FRAME_RATES } else { super::pages::FRAME_RATES };
                let mut items: Vec<MenuItem> = rates
                    .iter()
                    .map(|&hz| self.choice(trf!("{n} fps", n = hz), !monitor && fixed == hz, TaskGroup::Recording, move |c| set(c, hz, false)))
                    .collect();
                let layout = crate::ui::window::known_layout().unwrap_or_default();
                let known = layout.refresh_rates();
                if !known.is_empty() {
                    items.push(MenuItem::Separator);
                    // The monitor the recording shows (most of), whichever that is.
                    let current = self.choice(tr("Current Monitor"), monitor, TaskGroup::Recording, move |c| set(c, fixed, true));
                    items.push(match known.as_slice() {
                        [(hz, _)] => current.detail(trf!("{n} Hz", n = hz)),
                        _ => current.detail(tr("The one being recorded")),
                    });
                    // Monitors with different rates: each one's rate, kept whatever is recorded.
                    if known.len() > 1 {
                        for (hz, m) in known {
                            let name = if m.description.is_empty() { m.name.clone() } else { m.description.clone() };
                            let on = !monitor && fixed == hz && !rates.contains(&hz);
                            items.push(self.choice(trf!("{name}: {n} fps", name = name, n = hz), on, TaskGroup::Recording, move |c| set(c, hz, false)));
                        }
                    }
                }
                if !monitor && !rates.contains(&fixed) && !items.iter().any(|i| matches!(i, MenuItem::Action(a) if a.checked == Some(true))) {
                    // A rate set in the configuration file.
                    items.insert(0, self.choice(trf!("{n} fps", n = fixed), true, TaskGroup::Recording, move |c| set(c, fixed, false)));
                }
                items
            }
            Pick::RegionClick(b) => {
                fn of(c: &mut Config, b: u8) -> &mut RegionClick {
                    let r = &mut c.region;
                    [&mut r.right_click, &mut r.middle_click, &mut r.back_click, &mut r.forward_click].into_iter().nth(b.min(3) as usize).expect("four buttons")
                }
                let now = *of(&mut c.clone(), b);
                RegionClick::ALL.into_iter().map(|a| self.choice(super::pages::region_click(a), a == now, TaskGroup::Region, move |c| *of(c, b) = a)).collect()
            }
            Pick::Speaker => self.devices(&self.speakers, false, &c.recording.speaker_device, tr("Default Output"), |c, d| c.recording.speaker_device = d),
            Pick::Microphone => self.devices(&self.speakers, true, &c.recording.microphone_device, tr("Default Microphone"), |c, d| c.recording.microphone_device = d),
            Pick::Camera => self.devices(&self.cameras, false, &c.recording.webcam.device, tr("First Webcam Found"), |c, d| c.recording.webcam.device = d),
            Pick::Share => {
                let mut items: Vec<MenuItem> = AppState::get(cx)
                    .registry
                    .share_targets()
                    .into_iter()
                    .map(|s| {
                        let id = s.id.clone();
                        self.choice(s.name, c.share_service == id, TaskGroup::AfterUpload, move |c| crate::command::switch(&mut c.share_service, id.clone()))
                    })
                    .collect();
                if !c.upload.custom_share_url.trim().is_empty() || c.share_service == "custom_template" {
                    let id = "custom_template".to_string();
                    items.push(self.choice(tr("Custom URL Template"), c.share_service == id, TaskGroup::AfterUpload, move |c| crate::command::switch(&mut c.share_service, id.clone())));
                }
                items
            }
        }
    }

    /// The devices of a kind, the default one first.
    fn devices(&self, found: &Found, microphone: bool, now: &Device, default: &'static str, set: fn(&mut Config, Device)) -> Vec<MenuItem> {
        let item = |d: Device, name: SharedString| self.choice(name, d.id == now.id, TaskGroup::Recording, move |c| set(c, d.clone()));
        let mut items = vec![item(Device::default(), default.into()), MenuItem::Separator];
        let mut listed = Vec::new();
        match found {
            Found::Looking => items.push(MenuItem::action(tr("Looking for devices…"), |_, _| {}).enabled(false)),
            Found::None(why) => items.push(MenuItem::action(why.clone(), |_, _| {}).enabled(false)),
            Found::Some(all) => {
                listed = all.iter().filter(|(m, ..)| *m == microphone).map(|(_, id, name)| Device { id: id.clone(), name: name.clone() }).collect();
                if listed.is_empty() {
                    items.push(MenuItem::action(tr("None found"), |_, _| {}).enabled(false));
                }
            }
        }
        // The chosen one stays in the list while it isn't connected.
        if !now.id.is_empty() && *found != Found::Looking && !listed.iter().any(|d| d.id == now.id) {
            items.push(item(now.clone(), trf!("{name} (not connected)", name = now.name).into()));
        }
        items.extend(listed.into_iter().map(|d| item(d.clone(), d.name.into())));
        items
    }

    /// Give the hotkey another task; a name that just said what the task was follows it.
    fn set_task(&mut self, action: captare_core::HotkeyAction, cx: &mut Context<Self>) {
        let Some(i) = self.target.index(AppState::config(cx)) else { return };
        AppState::update_config(cx, |c| {
            let old = c.workflows[i].name.clone();
            crate::ui::main_window::set_row_task(&mut c.workflows, Some(i), action);
            let new = c.workflows[i].name.clone();
            c.workflow_renamed(&old, &new);
        });
        if let Some(w) = AppState::config(cx).workflows.get(i) {
            self.target = Target::Workflow(i, w.name.clone());
        }
        // Outside this window's update: it draws every window again.
        cx.defer(crate::ui::main_window::shortcuts_changed);
        cx.notify();
    }
}
