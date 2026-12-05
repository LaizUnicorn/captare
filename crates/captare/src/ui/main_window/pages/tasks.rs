//! After capture / after upload task pages.

use crate::ui::main_window::*;

impl MainWindow {
    pub(in crate::ui::main_window) fn page_tasks(&mut self, t: &Theme, window: &mut Window, cx: &mut Context<Self>) -> gpui::Div {
        // Copy only what this page shows; the closures below need `cx` mutably.
        let (ts, output, beautify_preset, preset_names) = {
            let c = AppState::config(cx);
            (c.task.clone(), c.output.clone(), c.beautify_preset.clone(), c.effect_presets.iter().map(|p| p.name.clone()).collect::<Vec<_>>())
        };
        // "Add image effects" uses the chosen preset, else the first one (as the pipeline does).
        let effects_preset = ts.effects_preset.clone().filter(|n| preset_names.contains(n)).or_else(|| preset_names.first().cloned());
        let mut fx = div().flex().flex_wrap().gap_1();
        for name in &preset_names {
            let sel = effects_preset.as_deref() == Some(name.as_str());
            let n = name.clone();
            fx = fx.child(choice_button(ElementId::Name(format!("fx-{name}").into()), name.clone(), sel, t).on_click(
                move |_, _, cx| {
                    let v = n.clone();
                    AppState::update_config(cx, |c| c.task.effects_preset = Some(v));
                    cx.refresh_windows();
                },
            ));
        }
        let mut ac = card(Some(tr("After Capture")), t);
        for task in AfterCaptureTask::all() {
            let task = *task;
            let on = ts.after_capture.contains(&task);
            ac = ac.child(row(
                tr(task.label()),
                None,
                switch(ElementId::Name(format!("ac-{task:?}").into()), on, t).on_click(move |_, _, cx| {
                    let mut list = AppState::config(cx).task.after_capture.clone();
                    crate::tray::toggle_task(&mut list, task);
                    AppState::get(cx).commands.send(Command::SetAfterCapture { tasks: list });
                }),
                t,
            ));
        }
        let mut presets = div().flex().flex_wrap().gap_1();
        for name in preset_names {
            let sel = beautify_preset == name;
            presets = presets.child(choice_button(ElementId::Name(format!("bp-{name}").into()), name.clone(), sel, t).on_click(
                move |_, _, cx| {
                    let v = name.clone();
                    AppState::update_config(cx, |c| c.beautify_preset = v);
                    cx.refresh_windows();
                },
            ));
        }
        let fname = self.bound_text("fname", ts.filename_template.clone(), captare_core::task::DEFAULT_FILENAME_TEMPLATE, |c, v| c.task.filename_template = v, window, cx);
        let sub = self.bound_text("subfolder", ts.subfolder_template.clone(), "%y-%mo", |c, v| c.task.subfolder_template = v, window, cx);
        let dir = self.bound_text(
            "outdir",
            output.screenshots_dir.display().to_string(),
            "~/Pictures/Captare",
            |c, v| c.output.screenshots_dir = captare_core::fsutil::expand_home(&v),
            window,
            cx,
        );
        let preview = {
            let ctx = captare_core::naming::NameContext {
                width: Some(1920),
                height: Some(1080),
                window_title: Some("Window".into()),
                process_name: Some("firefox".into()),
                auto_increment: output.auto_increment + 1,
            };
            let s = captare_core::naming::expand(&ts.subfolder_template, &ctx);
            let n = captare_core::naming::file_name(&ts.filename_template, &ctx);
            format!("{}/{}{}.{}", output.screenshots_dir.display(), if s.is_empty() { String::new() } else { format!("{s}/") }, n, output.format.extension())
        };
        let fmt = output.format;
        let ent = cx.entity();
        div().flex().flex_col().gap_3().child(heading(tr("After Capture"), t)).child(muted(tr("What happens after each capture, in order. Workflows can override these."), t)).child(
            div().flex().flex_wrap().gap_3().items_start().child(div().flex_1().min_w(px(320.0)).child(ac)).child(
                div()
                    .flex_1()
                    .min_w(px(320.0))
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(
                        card(Some(tr("File Naming")), t)
                            .child(row(tr("Folder"), None, div().w(px(280.0)).max_w_full().child(dir), t))
                            .child(row(
                                tr("Organize Folders"),
                                Some(tr("Group screenshots into a folder per month, per week inside each month, or per year")),
                                segmented(
                                    "folder-layout",
                                    &[(FolderLayout::Month, tr("Month")), (FolderLayout::Week, tr("Week")), (FolderLayout::Year, tr("Year"))],
                                    &FolderLayout::detect(&ts.subfolder_template),
                                    {
                                        let ent = cx.entity();
                                        move |l, cx| {
                                            if let Some(tpl) = l.template() {
                                                AppState::update_config(cx, |c| c.task.subfolder_template = tpl);
                                                ent.update(cx, |_, cx| cx.notify());
                                            }
                                        }
                                    },
                                    t,
                                ),
                                t,
                            ))
                            .child(row(tr("Subfolder"), Some(tr("%y year · %mo month · %wy week · %d day")), div().w(px(280.0)).max_w_full().child(sub), t))
                            .child(row(tr("File Name"), Some(tr("%pn program · %h %mi %s time · %ra random · %t window title · %i counter")), div().w(px(280.0)).max_w_full().child(fname), t))
                            .child(div().w_full().min_w_0().text_xs().text_color(t.text_muted).truncate().child(preview))
                            .child(row(
                                tr("Format"),
                                None,
                                segmented(
                                    "fmt",
                                    &[(ImageFormat::Png, "PNG"), (ImageFormat::Jpeg, "JPEG"), (ImageFormat::Webp, "WebP"), (ImageFormat::Bmp, "BMP"), (ImageFormat::Tiff, "TIFF")],
                                    &fmt,
                                    move |f, cx| {
                                        AppState::update_config(cx, |c| c.output.format = f);
                                        ent.update(cx, |_, cx| cx.notify());
                                    },
                                    t,
                                ),
                                t,
                            )),
                    )
                    .child(card(Some(tr("Add Image Effects")), t).child(muted(tr("Effect preset used by the \"Add image effects\" task"), t)).child(fx))
                    .child(card(Some(tr("Beautify Image")), t).child(muted(tr("Effect preset used by the \"Beautify image\" task"), t)).child(presets)),
            ),
        )
    }

    pub(in crate::ui::main_window) fn page_after_upload(&mut self, t: &Theme, cx: &mut Context<Self>) -> gpui::Div {
        let (after_upload, share_service, url_shortener) = {
            let c = AppState::config(cx);
            (c.task.after_upload.clone(), c.share_service.clone(), c.task.url_shortener.clone())
        };
        let mut au = card(Some(tr("After Upload")), t);
        for task in AfterUploadTask::all() {
            let task = *task;
            let on = after_upload.contains(&task);
            au = au.child(row(
                tr(task.label()),
                None,
                switch(ElementId::Name(format!("au-{task:?}").into()), on, t).on_click(move |_, _, cx| {
                    AppState::update_config(cx, |c| {
                        let l = &mut c.task.after_upload;
                        if let Some(i) = l.iter().position(|x| *x == task) {
                            l.remove(i);
                        } else {
                            l.push(task);
                        }
                    });
                    cx.refresh_windows();
                }),
                t,
            ));
        }
        let mut shares = div().flex().flex_wrap().gap_1();
        for svc in AppState::get(cx).registry.share_targets() {
            let id = svc.id.clone();
            let sel = share_service == id;
            shares = shares.child(choice_button(ElementId::Name(format!("svc-{id}").into()), svc.name, sel, t).on_click(
                move |_, _, cx| {
                    let v = id.clone();
                    AppState::update_config(cx, |c| c.share_service = v);
                    cx.refresh_windows();
                },
            ));
        }
        let registry = AppState::get(cx).registry.clone();
        let shortener = registry.get(&url_shortener).map(|u| u.name()).unwrap_or(url_shortener);
        let ent = cx.entity();
        div().flex().flex_col().gap_3().child(heading(tr("After Upload"), t)).child(muted(tr("What happens after a file is uploaded, in order."), t)).child(
            div().flex().flex_wrap().gap_3().items_start().child(div().flex_1().min_w(px(320.0)).child(au)).child(
                div()
                    .flex_1()
                    .min_w(px(320.0))
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(card(Some(tr("URL Shortener")), t).child(row(
                        shortener,
                        Some(tr("Used by the \"Shorten URL\" task")),
                        button("au-change-shortener", tr("Change…"), ButtonKind::Normal, t).on_click(move |_, _, cx| {
                            ent.update(cx, |mw, cx| {
                                mw.page = Page::Destinations;
                                mw.dest_kind = DataKind::Url;
                                cx.notify();
                            })
                        }),
                        t,
                    )))
                    .child(card(Some(tr("Share URL")), t).child(muted(tr("Service opened by the \"Share URL\" task"), t)).child(shares)),
            ),
        )
    }
}

/// A preset / service choice: user-named, so a long name is cut with an ellipsis instead
/// of running out of the card.
fn choice_button(id: ElementId, name: impl Into<SharedString>, selected: bool, t: &Theme) -> gpui::Stateful<gpui::Div> {
    button(id, "", if selected { ButtonKind::Primary } else { ButtonKind::Normal }, t).flex_shrink(1.0).min_w_0().max_w_full().child(div().min_w_0().truncate().child(name.into()))
}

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

#[cfg(test)]
mod folder_layout_tests {
    use super::FolderLayout;

    #[test]
    fn presets_round_trip_and_custom_is_kept() {
        for l in [FolderLayout::Month, FolderLayout::Week, FolderLayout::Year] {
            assert_eq!(FolderLayout::detect(&l.template().unwrap()), l);
        }
        assert_eq!(FolderLayout::detect("%y-%mo/Woche %wy"), FolderLayout::Week);
        assert_eq!(FolderLayout::detect("%y/%mo/%d"), FolderLayout::Custom);
        assert_eq!(FolderLayout::detect(""), FolderLayout::Custom);
    }
}
