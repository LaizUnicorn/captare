//! Image effects page: the effect presets (edit, rename, duplicate, reorder, delete,
//! import and export).

use crate::ui::effects::{delete_preset, export_preset, import_presets, rename_preset, unique_preset_name};
use crate::ui::main_window::*;

/// File dialog filter for preset files (translated name).
fn preset_filter() -> [(&'static str, &'static [&'static str]); 1] {
    [(tr("Effect presets"), &["json", "toml", "sxie"])]
}

impl MainWindow {
    pub(in crate::ui::main_window) fn page_effects(&mut self, t: &Theme, window: &mut Window, cx: &mut Context<Self>) -> gpui::Div {
        let (presets, after_capture, beautify) = {
            let c = AppState::config(cx);
            // The after-capture task uses the chosen preset, else the first one.
            let ac = c.task.effects_preset.clone().filter(|n| c.effect_preset(n).is_some()).or_else(|| c.effect_presets.first().map(|p| p.name.clone()));
            (c.effect_presets.clone(), ac, c.beautify_preset.clone())
        };
        let n = presets.len();
        #[cfg(debug_assertions)]
        if let Some(v) = crate::debug_hooks::value(crate::debug_hooks::EFFECTS_PRESET) {
            static DONE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
            if !DONE.swap(true, std::sync::atomic::Ordering::Relaxed) {
                match v.strip_prefix("rename:").and_then(|i| i.parse::<usize>().ok()) {
                    Some(i) => self.effects_rename = presets.get(i).map(|p| (p.name.clone(), Some("A preset named \"x\" already exists.".into()))),
                    None => cx.defer(move |cx| crate::ui::effects::open_preset(v, cx)),
                }
            }
        }
        let mut list = div().flex().flex_col().gap_2();
        if presets.is_empty() {
            list = list.child(card(None, t).child(muted(tr("No presets yet. Create one with New Preset or import one."), t)));
        }
        for (i, p) in presets.iter().enumerate() {
            let names: Vec<_> = p.effects.iter().filter(|e| e.enabled).map(|e| tr(e.effect.name())).collect();
            let summary = if names.is_empty() { tr("No effects").to_string() } else { names.join(" → ") };
            let name = p.name.clone();
            let renaming = self.effects_rename.as_ref().filter(|(r, _)| *r == name).map(|(_, err)| err.clone());
            let title: gpui::AnyElement = match renaming {
                Some(err) => {
                    let (state, field) = text_field(ElementId::Name(format!("fx-rename-{name}").into()), name.clone(), tr("Preset name"), window, cx);
                    let typed = state.read(cx).as_str().to_string();
                    let (old, old2) = (name.clone(), name.clone());
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .child(div().flex_1().min_w_0().child(field))
                                .child(button(ElementId::Name(format!("fx-rename-ok-{i}").into()), tr("Save"), ButtonKind::Primary, t).on_click(cx.listener(move |mw, _, _, cx| {
                                    let mut res = Ok(());
                                    let new = typed.trim().to_string();
                                    AppState::update_config(cx, |c| res = rename_preset(c, &old, &new));
                                    match res {
                                        Ok(()) => {
                                            crate::ui::effects::preset_renamed(&old, &new, cx);
                                            mw.effects_rename = None;
                                        }
                                        Err(e) => {
                                            crate::trail::error("cannot rename the effect preset", &e);
                                            mw.effects_rename = Some((old.clone(), Some(e)))
                                        }
                                    }
                                    cx.notify();
                                })))
                                .child(button(ElementId::Name(format!("fx-rename-cancel-{i}").into()), tr("Cancel"), ButtonKind::Normal, t).on_click(cx.listener(move |mw, _, _, cx| {
                                    if mw.effects_rename.as_ref().is_some_and(|(r, _)| *r == old2) {
                                        mw.effects_rename = None;
                                    }
                                    cx.notify();
                                }))),
                        )
                        .children(err.map(|e| div().text_xs().text_color(t.danger).child(e)))
                        .into_any_element()
                }
                None => div()
                    .flex()
                    // The badges go under the name when there's no room beside it.
                    .flex_wrap()
                    .items_center()
                    .gap_x_2()
                    .gap_y_1()
                    .child(
                        div()
                            .id(ElementId::Name(format!("fx-name-{i}").into()))
                            .min_w_0()
                            .max_w_full()
                            .truncate()
                            .text_sm()
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .tooltip(text_tooltip(name.clone()))
                            .child(name.clone()),
                    )
                    .when(after_capture.as_deref() == Some(name.as_str()), |d| d.child(badge(tr("After Capture"), t.success)))
                    .when(beautify == name, |d| d.child(badge(tr("Beautify"), t.accent)))
                    .into_any_element(),
            };
            let (n_edit, n_ren, n_dup, n_exp, n_del) = (name.clone(), name.clone(), name.clone(), p.clone(), name.clone());
            let small = |id: String, ic: &'static str, tip: &'static str| icon_button(ic, tip, t).id(ElementId::Name(id.into())).size(px(28.0));
            list = list.child(
                card(None, t).child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .gap_0p5()
                                .child(title)
                                .child(div().id(ElementId::Name(format!("fx-sum-{i}").into())).truncate().text_xs().text_color(t.text_muted).tooltip(text_tooltip(summary.clone())).child(summary)),
                        )
                        .child(
                            small(format!("fx-up-{i}"), "chevron-up", tr("Move Up")).when(i == 0, |d| d.opacity(0.35)).on_click(move |_, _, cx| {
                                // The list may have shrunk since it was drawn (Reload Config).
                                if i > 0 && i < AppState::config(cx).effect_presets.len() {
                                    AppState::update_config(cx, |c| c.effect_presets.swap(i, i - 1));
                                    cx.refresh_windows();
                                }
                            }),
                        )
                        .child(
                            small(format!("fx-down-{i}"), "chevron-down", tr("Move Down")).when(i + 1 == n, |d| d.opacity(0.35)).on_click(move |_, _, cx| {
                                if i + 1 < AppState::config(cx).effect_presets.len() {
                                    AppState::update_config(cx, |c| c.effect_presets.swap(i, i + 1));
                                    cx.refresh_windows();
                                }
                            }),
                        )
                        .child(small(format!("fx-ren-{i}"), "edit", tr("Rename")).on_click(cx.listener(move |mw, _, _, cx| {
                            mw.effects_rename = Some((n_ren.clone(), None));
                            cx.notify();
                        })))
                        .child(small(format!("fx-dup-{i}"), "copy", tr("Duplicate")).on_click(move |_, _, cx| {
                            AppState::update_config(cx, |c| {
                                if let Some(p) = c.effect_preset(&n_dup).cloned() {
                                    let name = unique_preset_name(c, &trf!("{name} Copy", name = p.name));
                                    let at = c.effect_presets.iter().position(|x| x.name == n_dup).map_or(c.effect_presets.len(), |i| i + 1);
                                    c.effect_presets.insert(at, captare_core::effects::EffectPreset { name, effects: p.effects });
                                }
                            });
                            cx.refresh_windows();
                        }))
                        .child(small(format!("fx-exp-{i}"), "save", tr("Export…")).on_click(move |_, _, cx| export(n_exp.clone(), cx)))
                        .child(small(format!("fx-del-{i}"), "trash", tr("Delete…")).on_click(move |_, _, cx| delete(n_del.clone(), cx)))
                        .child(
                            button(ElementId::Name(format!("edit-preset-{i}").into()), tr("Edit…"), ButtonKind::Normal, t)
                                .on_click(move |_, _, cx| crate::ui::effects::open_preset(n_edit.clone(), cx)),
                        ),
                ),
            );
        }
        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(heading(tr("Image Effects"), t))
            .child(muted(
                tr("Presets are applied by the \"Add Image Effects\" after-capture task and by Tools → Image Effects. The \"Beautify\" preset is used by the beautify task."),
                t,
            ))
            .child(list)
            .child(
                div()
                    .flex()
                    .gap_2()
                    .child(icon_text_button("new-preset", "plus", tr("New Preset"), ButtonKind::Normal, t).on_click(|_, _, cx| {
                        let mut name = String::new();
                        AppState::update_config(cx, |c| {
                            name = unique_preset_name(c, tr("New Preset"));
                            c.effect_presets.push(captare_core::effects::EffectPreset { name: name.clone(), effects: vec![] });
                        });
                        cx.refresh_windows();
                        crate::ui::effects::open_preset(name, cx);
                    }))
                    .child(icon_text_button("import-preset", "open", tr("Import…"), ButtonKind::Normal, t).on_click(|_, _, cx| import(cx))),
            )
    }
}

/// Ask, then delete a preset (closing its editor).
fn delete(name: String, cx: &mut App) {
    cx.spawn(async move |cx| {
        let answer = crate::ui::confirm::ask(
            crate::ui::confirm::Confirm {
                title: tr("Delete Preset").into(),
                heading: trf!("Delete the preset \"{name}\"?", name),
                warning: Vec::new(),
                message: tr("Tasks that use it switch to the first remaining preset.").into(),
                details: Vec::new(),
                changes: Vec::new(),
                confirm: tr("Delete").into(),
                cancel: tr("Cancel").into(),
                danger: true,
                checkbox: None,
                type_to_confirm: None,
            },
            cx,
        )
        .await;
        if answer.confirmed {
            cx.update(|cx| {
                AppState::update_config(cx, |c| delete_preset(c, &name));
                crate::ui::effects::preset_deleted(&name, cx);
                cx.refresh_windows();
            });
        }
    })
    .detach();
}

fn export(p: captare_core::effects::EffectPreset, cx: &mut App) {
    cx.spawn(async move |cx| {
        let text = export_preset(&p);
        let p = p.clone();
        let suggested = format!("{}.json", captare_core::fsutil::sanitize_file_name(&p.name));
        let r = cx
            .background_spawn(async move {
                match crate::ui::dialogs::save_file_dialog(tr("Export Effect Preset"), &suggested, &[(tr("Effect presets"), &["json", "toml"])])? {
                    Some(path) => {
                        std::fs::write(&path, text)?;
                        anyhow::Ok(Some(path))
                    }
                    None => Ok(None),
                }
            })
            .await;
        cx.update(|cx| match r {
            Ok(Some(path)) => page_notice(Page::Effects, trf!("Exported \"{name}\" to {path}.", name = p.name, path = path.display()), false, cx),
            Ok(None) => {}
            Err(e) => {
                crate::pipeline::error(tr("Cannot export the preset"), &e, cx);
                page_notice(Page::Effects, trf!("Cannot export the preset: {error}", error = format!("{e:#}")), true, cx);
            }
        });
    })
    .detach();
}

fn import(cx: &mut App) {
    cx.spawn(async move |cx| {
        let r = cx
            .background_spawn(async move {
                let Some(path) = crate::ui::dialogs::open_file_dialog(tr("Import Effect Presets"), false, false, &preset_filter())?.into_iter().next() else {
                    return anyhow::Ok(None);
                };
                if path.extension().is_some_and(|e| e.eq_ignore_ascii_case("sxie")) {
                    let p = captare_tools::effects_sharex::import(&path, &captare_core::paths::data_dir().join("effects"))?;
                    return Ok(Some((export_preset(&p.preset), p.left_out)));
                }
                let meta = std::fs::metadata(&path)?;
                anyhow::ensure!(meta.len() < 4 * 1024 * 1024, "{}", trf!("{path} is too large for a preset file", path = path.display()));
                Ok(Some((std::fs::read_to_string(&path)?, Vec::new())))
            })
            .await;
        cx.update(|cx| match r {
            Ok(Some((text, left_out))) => {
                let mut res = Ok(Vec::new());
                AppState::update_config(cx, |c| res = import_presets(c, &text));
                if let Ok(names) = &res {
                    log::info!("imported {} effect preset(s)", names.len());
                }
                match res {
                    Ok(names) => {
                        let mut text = trf!("Imported {names}.", names = names.iter().map(|n| format!("\"{n}\"")).collect::<Vec<_>>().join(", "));
                        if !left_out.is_empty() {
                            text = format!("{text} {}", trf!("Captare doesn't have these effects: {names}", names = left_out.join(", ")));
                        }
                        page_notice(Page::Effects, text, !left_out.is_empty(), cx)
                    }
                    Err(e) => {
                        crate::trail::error("cannot import effect presets", &e);
                        page_notice(Page::Effects, trf!("Cannot import presets: {error}", error = e), true, cx)
                    }
                }
                cx.refresh_windows();
            }
            Ok(None) => {}
            Err(e) => {
                crate::trail::error("cannot import effect presets", &e);
                page_notice(Page::Effects, trf!("Cannot import presets: {error}", error = format!("{e:#}")), true, cx)
            }
        });
    })
    .detach();
}
