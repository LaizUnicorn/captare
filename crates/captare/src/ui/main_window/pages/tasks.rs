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
            |c, v| {
                // Empty: back to the default folder (never the working directory).
                c.output.screenshots_dir = if v.trim().is_empty() { captare_core::paths::default_screenshots_dir() } else { captare_core::fsutil::expand_home(v.trim()) }
            },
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
                            .child(row(tr("Folder"), None, div().w(px(440.0)).max_w_full().child(dir), t))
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
                            .child(row(tr("Subfolder"), Some(tr("%y year · %mo month · %wy week · %d day")), div().w(px(440.0)).max_w_full().child(sub), t))
                            .child(row(tr("File Name"), Some(tr("%pn program · %h %mi %s time · %ra random · %t window title · %i counter")), div().w(px(440.0)).max_w_full().child(fname), t))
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
                    .child(card(Some(tr("Add Image Effects")), t).child(muted(tr("Effect preset used by the \"Add Image Effects\" task"), t)).child(fx))
                    .child(card(Some(tr("Beautify Image")), t).child(muted(tr("Effect preset used by the \"Beautify Image\" task"), t)).child(presets)),
            ),
        )
    }

    pub(in crate::ui::main_window) fn page_after_upload(&mut self, t: &Theme, window: &mut Window, cx: &mut Context<Self>) -> gpui::Div {
        let formats = self.link_format_card(t, window, cx);
        let own = self.copy_formats_card(t, window, cx);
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
        .child(div().flex().flex_wrap().gap_3().items_start().child(div().flex_1().min_w(px(320.0)).child(formats)).child(div().flex_1().min_w(px(320.0)).child(own)))
    }

    /// A labelled text field across the card's width.
    fn wide_field(label: &'static str, help: Option<&'static str>, field: gpui::AnyElement, t: &Theme) -> gpui::Div {
        div()
            .flex()
            .flex_col()
            .gap_1()
            .py_1()
            .child(div().text_sm().child(label))
            .child(field)
            .children(help.map(|h| div().text_xs().text_color(t.text_muted).child(h)))
    }

    /// What is copied, opened and shown after an upload, and the link rules.
    fn link_format_card(&mut self, t: &Theme, window: &mut Window, cx: &mut Context<Self>) -> gpui::Div {
        let o = AppState::config(cx).task.output.clone();
        let copy = self.bound_text("lf-copy", o.clipboard_format.clone(), "$result", |c, v| c.task.output.clipboard_format = v, window, cx);
        let open = self.bound_text("lf-open", o.open_url_format.clone(), "$result", |c, v| c.task.output.open_url_format = v, window, cx);
        let note = self.bound_text("lf-note", o.notification_format.clone(), "$result", |c, v| c.task.output.notification_format = v, window, cx);
        let pattern = self.bound_text("lf-re", o.url_replace_pattern.clone(), "^https://bucket\\.example\\.com/", |c, v| c.task.output.url_replace_pattern = v, window, cx);
        let with = self.bound_text("lf-with", o.url_replace_with.clone(), "https://cdn.example.com/", |c, v| c.task.output.url_replace_with = v, window, cx);
        let bad = (!o.url_replace_pattern.trim().is_empty()).then(|| o.apply_rules("https://a.invalid/").err()).flatten();
        let auto = if o.auto_shorten_length == 0 { tr("Off").to_string() } else { trf!("Over {n} characters", n = o.auto_shorten_length) };
        card(Some(tr("Link Format")), t)
            .child(muted(tr("$result is the short link, else the link, else the file. Also: $url, $shorturl, $thumbnailurl, $deletionurl, $filepath, $filename, $filenamenoext, $folderpath, $foldername, $uploadtime, the date codes of file names, and %n for a new line."), t))
            .child(Self::wide_field(tr("Copied to the Clipboard"), Some(tr("By the \"Copy URL to Clipboard\" task")), copy, t))
            .child(Self::wide_field(tr("Opened"), Some(tr("By the \"Open URL\" task")), open, t))
            .child(Self::wide_field(tr("Notification Text"), None, note, t))
            .child(Self::wide_field(tr("Rewrite Links Matching"), Some(tr("A regular expression; leave empty to keep links as they are")), pattern, t))
            .children(bad.map(|e| div().text_xs().text_color(t.danger).child(trf!("Not a valid regular expression: {e}", e = e.lines().last().unwrap_or_default().to_string()))))
            .child(Self::wide_field(tr("Replace With"), Some(tr("$1, $2… put back what the groups matched")), with, t))
            .child(row(tr("Force HTTPS"), Some(tr("Turn http:// links into https://")), self.toggle("lf-https", o.force_https, |c| c.task.output.force_https = !c.task.output.force_https, t), t))
            .child(row(
                tr("Shorten Long Links"),
                Some(tr("Shorten links longer than this even without the \"Shorten URL\" task")),
                stepper("lf-auto", auto, 150.0, false, t, cx, |_, dir, shift, cx| {
                    AppState::update_config(cx, |c| {
                        let step = if shift { 100 } else { 10 };
                        c.task.output.auto_shorten_length = (c.task.output.auto_shorten_length as i64 + dir * step).clamp(0, 2000) as u32;
                    });
                    cx.notify();
                }),
                t,
            ))
    }

    /// The user's own copy formats, offered in History and the After Upload window.
    fn copy_formats_card(&mut self, t: &Theme, window: &mut Window, cx: &mut Context<Self>) -> gpui::Div {
        let list = AppState::config(cx).upload.copy_formats.clone();
        let mut c = card(Some(tr("Your Copy Formats")), t).child(muted(tr("Extra \"Copy\" choices in History and the After Upload window, with the same variables."), t));
        for (i, f) in list.iter().enumerate() {
            let name = self.bound_text(&format!("cf-name-{i}"), f.name.clone(), tr("Name"), move |c, v| {
                if let Some(f) = c.upload.copy_formats.get_mut(i) {
                    f.name = v;
                }
            }, window, cx);
            let fmt = self.bound_text(&format!("cf-fmt-{i}"), f.format.clone(), "[$filename]($url)", move |c, v| {
                if let Some(f) = c.upload.copy_formats.get_mut(i) {
                    f.format = v;
                }
            }, window, cx);
            c = c.child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .py_1()
                    .child(div().w(px(140.0)).flex_none().child(name))
                    .child(div().flex_1().min_w_0().child(fmt))
                    .child(icon_button("trash", tr("Remove"), t).id(ElementId::Name(format!("cf-del-{i}").into())).on_click(move |_, _, cx| {
                        AppState::update_config(cx, |c| {
                            if i < c.upload.copy_formats.len() {
                                c.upload.copy_formats.remove(i);
                            }
                        });
                        cx.refresh_windows();
                    })),
            );
        }
        c.when(list.len() < 32, |c| {
            c.child(div().pt_1().child(button("cf-add", tr("Add Format"), ButtonKind::Normal, t).on_click(|_, _, cx| {
                AppState::update_config(cx, |c| c.upload.copy_formats.push(captare_core::result_format::CopyFormat { name: String::new(), format: "$url".into() }));
                cx.refresh_windows();
            })))
        })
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
