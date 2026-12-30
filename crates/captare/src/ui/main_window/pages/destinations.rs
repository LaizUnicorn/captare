//! Destinations page: uploader list, per-uploader settings and sign-in.

use crate::ui::main_window::*;

impl MainWindow {
    pub(in crate::ui::main_window) fn page_destinations(&mut self, t: &Theme, window: &mut Window, cx: &mut Context<Self>) -> gpui::Div {
        #[cfg(debug_assertions)]
        {
            static ONCE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
            if let Some(id) = crate::debug_hooks::value(crate::debug_hooks::DESTINATION)
                && !ONCE.swap(true, std::sync::atomic::Ordering::Relaxed)
                && let Some(u) = AppState::get(cx).registry.get(&id)
            {
                self.dest_kind = u.kinds()[0];
                self.configuring = Some(id);
            }
        }
        // Copy only the destination and uploader options; the closures below need `cx` mutably.
        let (current, uploader_options, fallbacks) = {
            let c = AppState::config(cx);
            let current = match self.dest_kind {
                DataKind::Image => &c.task.image_destination,
                DataKind::Text => &c.task.text_destination,
                DataKind::File => &c.task.file_destination,
                DataKind::Url => &c.task.url_shortener,
            };
            (current.clone(), c.uploaders.clone(), crate::headless::fallbacks(&c.task, self.dest_kind).to_vec())
        };
        let opts_of = |id: &str| uploader_options.get(id).cloned().unwrap_or_default();
        let registry = AppState::get(cx).registry.clone();
        let ent = cx.entity();
        let kinds = [(DataKind::Image, tr("Images")), (DataKind::Text, tr("Text")), (DataKind::File, tr("Files")), (DataKind::Url, tr("URL Shortener"))];
        let mut list = div().flex().flex_col().gap_1();
        let mut uploaders = registry.list(self.dest_kind);
        uploaders.sort_by_key(|u| (category(u.category()).0, u.name().to_lowercase()));
        let mut last_cat = None;
        for u in uploaders {
            let cat = u.category();
            if last_cat != Some(cat) {
                last_cat = Some(cat);
                let title = category(cat).1;
                list = list.child(div().px_3().pt_2().pb_1().text_xs().font_weight(gpui::FontWeight::SEMIBOLD).text_color(t.text_muted).child(title.to_uppercase()));
            }
            let id = u.id();
            let sel = id == current;
            let configured = u.is_configured(&opts_of(&id), &AppState::get(cx).secrets);
            let kind = self.dest_kind;
            let id2 = id.clone();
            let id3 = id.clone();
            let has_fields = !u.fields().is_empty();
            let hover = t.surface_hover;
            let fb_pos = fallbacks.iter().position(|f| *f == id);
            let id4 = id.clone();
            list = list.child(
                div()
                    .id(ElementId::Name(format!("dest-{id}").into()))
                    .flex()
                    .items_center()
                    .gap_3()
                    .px_3()
                    .h(px(40.0))
                    .rounded(px(t.radius))
                    .cursor_pointer()
                    .when(sel, |d| d.bg(t.selection_bg()))
                    .when(!sel, |d| d.hover(move |s| s.bg(hover)))
                    .on_click(move |_, _, cx| {
                        let id = id2.clone();
                        AppState::update_config(cx, |c| match kind {
                            DataKind::Image => crate::command::switch(&mut c.task.image_destination, id),
                            DataKind::Text => crate::command::switch(&mut c.task.text_destination, id),
                            DataKind::File => crate::command::switch(&mut c.task.file_destination, id),
                            DataKind::Url => crate::command::switch(&mut c.task.url_shortener, id),
                        });
                        cx.refresh_windows();
                    })
                    .child(div().size(px(8.0)).rounded_full().bg(if sel { t.accent } else { with_alpha(t.border, 0.0) }))
                    .child(div().flex_1().min_w_0().truncate().text_sm().child(u.name()))
                    .when(!configured, |d| d.child(badge(tr("Needs setup"), t.warning)))
                    .when_some(fb_pos, |d, i| d.child(badge(trf!("Fallback {n}", n = i + 1), t.accent)))
                    .when(!sel && (configured || fb_pos.is_some()), |d| {
                        let tip = if fb_pos.is_some() { tr("Stop Using as Fallback") } else { tr("Use as Fallback When an Upload Fails") };
                        d.child(icon_button("cloud", tip, t).id(ElementId::Name(format!("fb-{id}").into())).on_click(move |_, _, cx| {
                            let id = id4.clone();
                            AppState::update_config(cx, |c| {
                                let l = match kind {
                                    DataKind::Image => &mut c.task.fallbacks.image,
                                    DataKind::Text => &mut c.task.fallbacks.text,
                                    DataKind::File => &mut c.task.fallbacks.file,
                                    DataKind::Url => &mut c.task.fallbacks.url,
                                };
                                if l.contains(&id) {
                                    l.retain(|d| *d != id);
                                } else {
                                    l.push(id);
                                }
                            });
                            cx.stop_propagation();
                            cx.refresh_windows();
                        }))
                    })
                    .when(has_fields, |d| {
                        d.child(icon_button("settings", tr("Configure"), t).on_click(cx.listener(move |mw, _, _, cx| {
                            mw.configuring = Some(id3.clone());
                            cx.stop_propagation();
                            cx.notify();
                        })))
                    }),
            );
        }
        let config_panel = self.configuring.clone().and_then(|id| registry.get(&id)).map(|u| {
            let id = u.id();
            let mut panel = card(Some(&soft_wrap(&trf!("{uploader} settings", uploader = u.name()))), t);
            for f in u.fields() {
                let key = f.key;
                let cfg_key = format!("{id}.{key}");
                let control: gpui::AnyElement = match &f.kind {
                    FieldKind::Secret => self.bound_secret(cfg_key, "", window, cx).into_any_element(),
                    FieldKind::Bool => {
                        let on = opts_of(&id).get(key).and_then(|v| v.as_bool()).unwrap_or(f.default == "true");
                        let id2 = id.clone();
                        switch(ElementId::Name(format!("uf-{cfg_key}").into()), on, t)
                            .on_click(move |_, _, cx| {
                                let id = id2.clone();
                                AppState::update_config(cx, |c| {
                                    c.uploaders.entry(id).or_default().insert(key.to_string(), toml::Value::Boolean(!on));
                                });
                                cx.refresh_windows();
                            })
                            .into_any_element()
                    }
                    FieldKind::Choice(options) => {
                        let cur = opts_of(&id).get(key).and_then(|v| v.as_str().map(str::to_string)).unwrap_or_else(|| f.default.to_string());
                        let mut seg = div().flex().gap_1().flex_wrap();
                        for o in options {
                            let o2 = o.clone();
                            let id2 = id.clone();
                            seg = seg.child(
                                button(ElementId::Name(format!("uc-{cfg_key}-{o}").into()), if o.is_empty() { tr("Default").to_string() } else { o.clone() }, if *o == cur { ButtonKind::Primary } else { ButtonKind::Normal }, t)
                                    .on_click(move |_, _, cx| {
                                        let (id, v) = (id2.clone(), o2.clone());
                                        AppState::update_config(cx, |c| {
                                            c.uploaders.entry(id).or_default().insert(key.to_string(), toml::Value::String(v));
                                        });
                                        cx.refresh_windows();
                                    }),
                            );
                        }
                        seg.into_any_element()
                    }
                    FieldKind::OAuthSignIn => {
                        let signed_in = captare_upload::oauth::is_signed_in(&id, &AppState::get(cx).secrets);
                        let id2 = id.clone();
                        if signed_in {
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .child(badge(tr("Signed in"), t.success))
                                .child(button(ElementId::Name(format!("signout-{id}").into()), tr("Sign Out"), ButtonKind::Normal, t).on_click(move |_, _, cx| {
                                    let keys = captare_upload::oauth::sign_out_keys(&id2);
                                    let st = AppState::get_mut(cx);
                                    for k in keys {
                                        st.secrets.set(k, "");
                                    }
                                    let saved = st.secrets.save();
                                    crate::app::report_save(&saved, cx);
                                    cx.refresh_windows();
                                }))
                                .into_any_element()
                        } else {
                            icon_text_button(ElementId::Name(format!("signin-{id}").into()), "open", tr("Sign in…"), ButtonKind::Primary, t)
                                .on_click(move |_, _, cx| sign_in(id2.clone(), cx))
                                .into_any_element()
                        }
                    }
                    FieldKind::FilePath => {
                        let cur = opts_of(&id).get(key).and_then(|v| v.as_str().map(str::to_string)).unwrap_or_else(|| f.default.to_string());
                        let id2 = id.clone();
                        let id3 = id.clone();
                        // A shared or local web folder is one; the rest are key files.
                        let folder = key == "directory";
                        let field = self.bound_text(
                            &format!("uf-{cfg_key}"),
                            cur,
                            if folder { "/path/to/folder" } else { "/path/to/file" },
                            move |c, v| {
                                c.uploaders.entry(id2).or_default().insert(key.to_string(), toml::Value::String(v));
                            },
                            window,
                            cx,
                        );
                        div()
                            .flex()
                            .gap_1()
                            .items_center()
                            .child(div().flex_1().min_w_0().child(field))
                            .child(icon_button("folder", tr("Browse…"), t).id(ElementId::Name(format!("browse-{cfg_key}").into())).on_click(move |_, _, cx| {
                                let id = id3.clone();
                                cx.spawn(async move |cx| {
                                    let title = if folder { tr("Choose Folder") } else { tr("Choose File") };
                                    let r = cx.background_spawn(async move { crate::ui::dialogs::open_file_dialog(title, false, folder, &[]) }).await;
                                    if let Err(e) = &r {
                                        cx.update(|cx| crate::pipeline::error(tr("File dialog failed"), e, cx));
                                    }
                                    if let Some(p) = r.ok().and_then(|v| v.into_iter().next()) {
                                        cx.update(|cx| {
                                            AppState::update_config(cx, |c| {
                                                c.uploaders.entry(id).or_default().insert(key.to_string(), toml::Value::String(p.display().to_string()));
                                            });
                                            cx.refresh_windows();
                                        });
                                    }
                                })
                                .detach();
                            }))
                            .into_any_element()
                    }
                    FieldKind::Text | FieldKind::Number | FieldKind::Multiline => {
                        let cur = opts_of(&id).get(key).map(|v| v.as_str().map(str::to_string).unwrap_or_else(|| v.to_string())).unwrap_or_else(|| f.default.to_string());
                        let id2 = id.clone();
                        let number = matches!(f.kind, FieldKind::Number);
                        let pick = captare_upload::browse::folder_key(&id) == Some(key) && u.is_configured(&opts_of(&id), &AppState::get(cx).secrets);
                        let field = self.bound_text(
                            &format!("uf-{cfg_key}"),
                            cur,
                            "",
                            move |c, v| {
                                let val = if number { v.trim().parse::<i64>().map(toml::Value::Integer).unwrap_or(toml::Value::String(v)) } else { toml::Value::String(v) };
                                c.uploaders.entry(id2).or_default().insert(key.to_string(), val);
                            },
                            window,
                            cx,
                        );
                        let id3 = id.clone();
                        div()
                            .flex()
                            .gap_1()
                            .items_center()
                            .child(div().flex_1().min_w_0().child(field))
                            .when(pick, |d| {
                                d.child(icon_button("folder", tr("Browse…"), t).id(ElementId::Name(format!("browse-{cfg_key}").into())).on_click(move |_, _, cx| crate::ui::tools_remote::pick_folder(id3.clone(), cx)))
                            })
                            .into_any_element()
                    }
                };
                // Help texts carry long console URLs: give them break points.
                let help = soft_wrap(tr(f.help));
                panel = panel.child(row(tr(f.label), (!f.help.is_empty()).then_some(help.as_str()), div().w(px(300.0)).max_w_full().child(control), t));
            }
            let help = u.help_url().map(|url| {
                let url = url.to_string();
                icon_text_button(ElementId::Name(format!("help-{id}").into()), "open", tr("Where to Get Credentials"), ButtonKind::Ghost, t)
                    .on_click(move |_, _, cx| AppState::get(cx).commands.send(Command::OpenUrl { url: url.clone() }))
            });
            // Extra accounts of this service (ShareX keeps lists of them): each one has its own
            // settings and secrets and is a destination of its own.
            let (base_id, acct_name) = match u.account() {
                Some((b, n)) => (b, Some(n)),
                None => (id.clone(), None),
            };
            let n_acc = registry.accounts_of(&base_id).len();
            // The key changes with the count, so the field empties after an account is added.
            let (name_state, name_el) = text_field(ElementId::Name(format!("acct-new-{base_id}-{n_acc}").into()), String::new(), "", window, cx);
            let base2 = base_id.clone();
            let add = icon_text_button(ElementId::Name(format!("acct-add-{base_id}").into()), "plus", tr("Add Account"), ButtonKind::Normal, t).on_click(cx.listener(move |mw, _, _, cx| {
                let name = name_state.read(cx).as_str().trim().to_string();
                let new_id = captare_upload::accounts::id(&base2, &name);
                let check = captare_upload::accounts::check_name(&name).and_then(|_| {
                    if AppState::config(cx).uploaders.contains_key(&new_id) || AppState::get(cx).registry.get(&new_id).is_some() {
                        anyhow::bail!("{}", tr("there is already an account with this name"))
                    }
                    Ok(())
                });
                if let Err(e) = check {
                    crate::pipeline::error(tr("Cannot add the account"), &e, cx);
                    return;
                }
                log::info!("new account {new_id}");
                AppState::update_config(cx, |c| {
                    c.uploaders.insert(new_id.clone(), toml::Table::new());
                });
                super::custom_uploaders::reload_registry(None, cx);
                mw.configuring = Some(new_id);
                cx.notify();
                cx.refresh_windows();
            }));
            let mut accounts = div()
                .flex()
                .flex_col()
                .gap_2()
                .mt_2()
                .pt_3()
                .border_t_1()
                .border_color(t.border)
                .child(div().text_sm().font_weight(gpui::FontWeight::SEMIBOLD).child(tr("Accounts")))
                .child(muted(tr("Add another account of this service: it gets its own settings and is listed as a destination of its own."), t))
                .child(div().flex().gap_2().items_center().child(div().flex_1().min_w_0().child(name_el)).child(add));
            if let Some(name) = acct_name {
                let (acct_id, base3) = (id.clone(), base_id.clone());
                accounts = accounts.child(
                    icon_text_button(ElementId::Name(format!("acct-rm-{id}").into()), "trash", trf!("Remove Account “{name}”", name = name), ButtonKind::Normal, t).on_click(cx.listener(
                        move |mw, _, _, cx| {
                            let prefix = format!("{acct_id}.");
                            AppState::update_config(cx, |c| {
                                c.uploaders.remove(&acct_id);
                                // Fallbacks are chosen one by one: drop the account rather than
                                // put the service's first account in its place.
                                let drop = |l: &mut Vec<String>| l.retain(|d| *d != acct_id);
                                c.task.fallbacks.lists_mut().into_iter().for_each(drop);
                                // Nor is it archived any more.
                                drop(&mut c.archive.destinations);
                                for w in c.workflows.iter_mut() {
                                    if let Some(t) = &mut w.task {
                                        t.fallbacks.lists_mut().into_iter().for_each(drop);
                                    }
                                }
                            });
                            let st = AppState::get_mut(cx);
                            let keys: Vec<String> = st.secrets.values.keys().filter(|k| k.starts_with(&prefix)).cloned().collect();
                            for k in keys {
                                st.secrets.set(k, "");
                            }
                            let saved = st.secrets.save();
                            crate::app::report_save(&saved, cx);
                            // Destinations that used the account go back to the service's first account.
                            super::custom_uploaders::reload_registry(Some((acct_id.clone(), Some(base3.clone()))), cx);
                            mw.configuring = Some(base3.clone());
                            cx.notify();
                            cx.refresh_windows();
                        },
                    )),
                );
            }
            panel
                .children(help)
                .child(div().text_xs().text_color(t.text_muted).child(tr("Secrets are stored separately in secrets.toml (mode 0600), never in config.toml.")))
                .child(accounts)
        });
        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(heading(tr("Destinations"), t))
            .child(muted(tr("Where uploads go. Custom uploaders (.sxcu) from ShareX work unchanged."), t))
            .when(!fallbacks.is_empty(), |d| {
                let names: Vec<String> = fallbacks.iter().map(|f| registry.get(f).map(|u| u.name()).unwrap_or_else(|| f.clone())).collect();
                d.child(muted(trf!("When an upload fails, Captare tries these in order: {names}", names = names.join(", ")), t))
            })
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_3()
                    .child(segmented(
                        "dkind",
                        &kinds,
                        &self.dest_kind,
                        move |k, cx| {
                            ent.update(cx, |mw, cx| {
                                mw.dest_kind = k;
                                mw.configuring = None;
                                cx.notify();
                            })
                        },
                        t,
                    ))
                    .child(div().flex_1())
                    .child(icon_text_button("import-sxcu", "plus", tr("Import .sxcu…"), ButtonKind::Normal, t).on_click(cx.listener(|_, _, _, cx| {
                        cx.spawn(async move |this, cx| {
                            let r = cx
                                .background_spawn(async {
                                    let files = crate::ui::dialogs::open_file_dialog(tr("Import Custom Uploader"), true, false, &[(tr("ShareX Custom Uploader"), &["sxcu", "json"])])?;
                                    anyhow::Ok(super::custom_uploaders::import_files(&files))
                                })
                                .await;
                            let (n, failed) = r.unwrap_or_else(|e| {
                                crate::trail::error("file dialog failed", &e);
                                (0, Some(e))
                            });
                            cx.update(|cx| {
                                if n > 0 {
                                    log::info!("imported {n} custom uploader(s)");
                                    let registry = captare_upload::Registry::load(AppState::config(cx));
                                    AppState::get_mut(cx).registry = std::sync::Arc::new(registry);
                                    // The Custom Uploaders page caches its file list.
                                    let _ = this.update(cx, |mw, _| mw.custom.invalidate());
                                    crate::pipeline::notify_text(trn!("Imported {n} custom uploader", "Imported {n} custom uploaders", n), "", cx);
                                    cx.refresh_windows();
                                }
                                if let Some(e) = failed {
                                    crate::pipeline::show_error(tr("Import failed"), &e, cx);
                                }
                            });
                        })
                        .detach();
                    })))
                    .child(
                        icon_text_button("manage-custom", "file", tr("Custom Uploaders…"), ButtonKind::Ghost, t).on_click(cx.listener(|mw, _, _, cx| mw.go(Page::CustomUploaders, cx))),
                    )
                    .child(icon_text_button("open-up-dir", "folder", tr("Uploaders Folder"), ButtonKind::Ghost, t).on_click(|_, _, cx| {
                        let d = captare_core::paths::custom_uploaders_dir();
                        crate::trail::failed("cannot create the uploaders folder", captare_core::fsutil::ensure_private_dir(&d).map_err(Into::into));
                        AppState::get(cx).commands.send(Command::OpenPath { path: d });
                    })),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_3()
                    .items_start()
                    .child(div().flex_1().min_w(px(280.0)).max_w(px(380.0)).child(card(None, t).child(list)))
                    .child(div().flex_1().min_w(px(320.0)).children(config_panel)),
            )
    }
}

/// Cancels the browser sign-in that was started last.
static SIGN_IN: std::sync::Mutex<Option<std::sync::Arc<std::sync::atomic::AtomicBool>>> = std::sync::Mutex::new(None);

/// Run an uploader's browser sign-in on a background thread and store the tokens. One that
/// is still waiting (its browser tab was closed) is given up: both need the same port.
fn sign_in(id: String, cx: &mut App) {
    let st = AppState::get(cx);
    let registry = st.registry.clone();
    let options = st.config.uploader_options(&id);
    let secrets = st.secrets.clone();
    let settings = st.config.upload.clone();
    // The service's name for the notice, not its id.
    let shown = registry.get(&id).map(|u| u.name()).unwrap_or_else(|| id.clone());
    let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    if let Some(old) = SIGN_IN.lock().unwrap_or_else(|e| e.into_inner()).replace(cancel.clone()) {
        old.store(true, std::sync::atomic::Ordering::SeqCst);
        log::debug!("an earlier sign-in is given up if it still waits");
    }
    log::info!("signing in to {id} in the browser");
    let at = std::time::Instant::now();
    crate::pipeline::notify_text(tr("Signing in…"), tr("Finish the sign-in in your browser."), cx);
    cx.spawn(async move |cx| {
        let id2 = id.clone();
        let r = cx
            .background_spawn(async move {
                captare_upload::oauth::authorize(&registry, &id2, &options, &secrets, &settings, &|url| captare_capture::portal::open_uri(url), &cancel)
            })
            .await;
        cx.update(|cx| match r {
            Ok(pairs) => {
                log::info!("signed in to {id} after {} ms ({} values to keep)", crate::trail::ms(at), pairs.len());
                let st = AppState::get_mut(cx);
                for (k, v) in pairs {
                    st.secrets.set(k, v);
                }
                let saved = st.secrets.save();
                crate::app::report_save(&saved, cx);
                crate::pipeline::notify_text(tr("Signed in"), shown.clone(), cx);
                cx.refresh_windows();
            }
            // Replaced by a newer sign-in.
            Err(e) if captare_upload::is_cancelled(&e) => log::info!("sign-in to {id} given up after {} ms", crate::trail::ms(at)),
            Err(e) => {
                log::debug!("sign-in to {id} ended after {} ms", crate::trail::ms(at));
                crate::pipeline::error(tr("Sign-in failed"), &e, cx)
            }
        });
    })
    .detach();
}
