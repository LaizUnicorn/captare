//! Settings → Archive: packing old captures into archives.

use captare_core::config::{ArchiveEncryption, ArchiveFormat, ArchiveLevel};
use captare_tools::archive::keys::{self, KeyKind, KeyPair};

use super::setting_rows::{Rows, block, card, row, segmented};
use crate::ui::main_window::*;

fn format_label(f: ArchiveFormat) -> &'static str {
    if f == ArchiveFormat::Zip { "Zip" } else { f.extension() }
}

impl MainWindow {
    pub(in crate::ui::main_window) fn archive_settings(&mut self, t: &Theme, window: &mut Window, cx: &mut Context<Self>) -> Rows {
        let a = AppState::config(cx).archive.clone();
        let ent = cx.entity();
        let refresh = move |cx: &mut App| ent.update(cx, |_, cx| cx.notify());
        let (r1, r3, r4) = (refresh.clone(), refresh.clone(), refresh.clone());
        let locked = crate::ui::motion::fold("set-encrypt", a.encrypt, window, cx);
        card(Some(tr("Archive")), t)
            .child(row(
                tr("Archive Old Captures"),
                Some(tr("Once a day, pack screenshots and recordings older than the age below into archives that follow your folder layout (one per month, week or year folder). The originals are removed only after every file is read back from the archive and matches. Also adds the Archive viewer")),
                self.toggle("arch-on", a.enabled, |c| c.archive.enabled = !c.archive.enabled, t),
                t,
            ))
            .child(row(
                tr("Older Than"),
                None,
                segmented(
                    "arch-age",
                    &[(30u32, tr("30 Days")), (60, tr("60 Days")), (90, tr("90 Days")), (180, tr("180 Days")), (365, tr("1 Year"))],
                    &a.older_than_days,
                    move |v, cx| {
                        AppState::update_config(cx, |c| c.archive.older_than_days = v);
                        r1(cx);
                    },
                    t,
                ),
                t,
            ))
            .child(row(
                tr("Format"),
                Some(tr("Every format is lossless. 7z (default on Windows) is small and opens in 7-Zip and Windows 11; tar.zst (default elsewhere) is fast; Zip opens everywhere; tar.xz is smallest and slowest")),
                self.choice_picker(ChoiceMenu::ArchiveFormat, format_label(a.format), t, cx),
                t,
            ))
            .children(a.format.has_levels().then(|| row(
                tr("Compression"),
                Some(tr("Higher is smaller and slower; nothing is lost at any level")),
                segmented(
                    "arch-level",
                    &[(ArchiveLevel::Fast, tr("Fast")), (ArchiveLevel::Normal, tr("Normal")), (ArchiveLevel::Best, tr("Best"))],
                    &a.level,
                    move |v, cx| {
                        AppState::update_config(cx, |c| c.archive.level = v);
                        r3(cx);
                    },
                    t,
                ),
                t,
            )))
            .child(row(tr("Screenshots"), Some(tr("Archive the screenshots folder")), self.toggle("arch-shots", a.include_screenshots, |c| c.archive.include_screenshots = !c.archive.include_screenshots, t), t))
            .child(row(tr("Recordings"), Some(tr("Archive the recordings folder")), self.toggle("arch-recs", a.include_recordings, |c| c.archive.include_recordings = !c.archive.include_recordings, t), t))
            .children({
                // Destinations whose files can be listed, downloaded and deleted.
                let st = AppState::get(cx);
                let dests = crate::archiving_remote::usable(&st.registry, &st.config, &st.secrets);
                dests.into_iter().map(|(id, name)| {
                    let on = a.destinations.contains(&id);
                    let id2 = id.clone();
                    row(
                        name,
                        Some(tr("Archive the old files Captare uploaded there, in place. Their links stop working; the files stay in the Archive viewer")),
                        self.toggle(&format!("arch-dest-{id}"), on, move |c| {
                            let d = &mut c.archive.destinations;
                            if let Some(i) = d.iter().position(|x| *x == id2) {
                                d.remove(i);
                            } else {
                                d.push(id2.clone());
                            }
                        }, t),
                        t,
                    )
                }).collect::<Vec<_>>()
            })
            .child(row(
                tr("Encrypt Archives"),
                Some(tr("Lock new archives so only you can open them")),
                self.toggle("arch-encrypt", a.encrypt, |c| c.archive.encrypt = !c.archive.encrypt, t),
                t,
            ))
        .group(locked, false, |g| {
            let c = g.child(row(
                tr("Lock With"),
                Some(match a.encryption {
                    ArchiveEncryption::PostQuantum => tr("Hybrid post-quantum key (ML-KEM-768 + X25519). Archives are age files: Captare, age 1.3+ and rage open them with the private key"),
                    ArchiveEncryption::Classic => tr("Classic X25519 key, for age tools without post-quantum support. Not safe against future quantum computers"),
                    ArchiveEncryption::Password => tr("AES-256 inside 7z and Zip; tar archives are wrapped in age with the password"),
                }),
                segmented(
                    "arch-lock",
                    &[(ArchiveEncryption::PostQuantum, tr("Post-Quantum Key")), (ArchiveEncryption::Classic, tr("Classic Key")), (ArchiveEncryption::Password, tr("Password"))],
                    &a.encryption,
                    move |v, cx| {
                        AppState::update_config(cx, |c| c.archive.encryption = v);
                        r4(cx);
                    },
                    t,
                ),
                t,
            ));
            match a.encryption {
                ArchiveEncryption::Password => c.child(row(
                    tr("Password"),
                    Some(tr("Kept encrypted with your other secrets; needed to open the archives")),
                    div().w(px(300.0)).max_w_full().child(self.bound_secret(crate::archiving::PASSWORD_KEY.into(), "", window, cx)),
                    t,
                )),
                _ => self.key_rows(c, &a.public_keys, a.encryption, a.key_file.clone(), t, window, cx),
            }
        })
        .child(block(
            format!("{} {}", tr("Archive Now"), tr("Open Archive Viewer")),
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_2()
                .pt_2()
                .map(|d| {
                    if crate::archiving::is_running() {
                        // Stops at the next file; what is packed and checked by then stays.
                        d.child(icon_text_button("arch-now", "archive", tr("Archiving…"), ButtonKind::Normal, t)).child(
                            button("arch-cancel", tr("Cancel"), ButtonKind::Normal, t).on_click(|_, _, cx| {
                                log::info!("archiving: cancel asked for");
                                crate::archiving::CANCEL.store(true, std::sync::atomic::Ordering::SeqCst);
                                cx.refresh_windows();
                            }),
                        )
                    } else {
                        d.child(icon_text_button("arch-now", "archive", tr("Archive Now"), ButtonKind::Normal, t).on_click(|_, _, cx| crate::archiving::run(true, cx)))
                    }
                })
                .child(icon_text_button("arch-view", "folder", tr("Open Archive Viewer"), ButtonKind::Normal, t).on_click(|_, _, cx| crate::ui::archive_window::open(cx))),
        ))
    }

    /// The archive formats, the system's default one marked.
    pub(in crate::ui::main_window) fn archive_format_menu(&self, cx: &App) -> Vec<MenuItem> {
        let now = AppState::config(cx).archive.format;
        ArchiveFormat::ALL
            .into_iter()
            .map(|f| {
                let item = MenuItem::action(format_label(f), move |_, cx| {
                    AppState::update_config(cx, |c| c.archive.format = f);
                    cx.refresh_windows();
                })
                .checked(f == now);
                if f == ArchiveFormat::default() { item.detail(tr("Default")) } else { item }
            })
            .collect()
    }

    #[allow(clippy::too_many_arguments)]
    fn key_rows(&mut self, mut c: Rows, keys_set: &[String], method: ArchiveEncryption, key_file: Option<std::path::PathBuf>, t: &Theme, window: &mut Window, cx: &mut Context<Self>) -> Rows {
        let want = if method == ArchiveEncryption::Classic { KeyKind::Classic } else { KeyKind::PostQuantum };
        let mut list = div().flex().flex_col().gap_1();
        for (i, k) in keys_set.iter().enumerate() {
            let kind = keys::parse_public(k).ok();
            let (label, color) = match kind {
                Some(KeyKind::PostQuantum) => (tr("Post-Quantum"), t.success),
                Some(KeyKind::Classic) => (tr("Classic"), t.warning),
                None => (tr("Invalid"), t.danger),
            };
            let unused = kind.is_some_and(|kd| kd != want) && keys_set.iter().any(|o| keys::parse_public(o).ok() == Some(want));
            // By characters: a key edited into the config by hand can hold anything.
            let chars: Vec<char> = k.chars().collect();
            let short = if chars.len() > 28 { format!("{}…{}", chars[..18].iter().collect::<String>(), chars[chars.len() - 8..].iter().collect::<String>()) } else { k.clone() };
            let full = k.clone();
            list = list.child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(badge(label, color))
                    .child(div().id(ElementId::Name(format!("arch-key-{i}").into())).flex_1().min_w_0().truncate().text_xs().font_family(crate::theme::mono_font()).tooltip(text_tooltip(full)).child(short))
                    .when(unused, |d| d.child(muted(tr("not used with this choice"), t).text_xs()))
                    .child(icon_button("trash", tr("Remove"), t).id(ElementId::Name(format!("arch-key-rm-{i}").into())).size(px(24.0)).on_click(move |_, _, cx| {
                        AppState::update_config(cx, |c| {
                            if i < c.archive.public_keys.len() {
                                c.archive.public_keys.remove(i);
                            }
                        });
                        cx.refresh_windows();
                    })),
            );
        }
        if keys_set.is_empty() {
            list = list.child(div().text_xs().text_color(t.warning).child(tr("No key yet: create a key pair or paste a public key")));
        }
        let (edited, field) = edited_text_field(ElementId::Name("arch-key-paste".into()), &self.archive_key_draft, "age1pq1…".into(), window, cx);
        if let Some(now) = edited {
            self.archive_key_draft = now;
            self.archive_key_error = None;
        }
        c = c.child(row(tr("Public Keys"), Some(tr("Archives are locked to these keys. Captare keeps only public keys")), list.w(px(340.0)).max_w_full(), t)).child(row(
            tr("Add a Public Key"),
            Some(self.archive_key_error.as_deref().unwrap_or(tr("Paste an age public key (age1pq1… post-quantum, or age1… classic)"))),
            div()
                .flex()
                .items_center()
                .gap_2()
                .w(px(340.0))
                .max_w_full()
                .child(div().flex_1().min_w_0().child(field))
                .child(button("arch-key-add", tr("Add"), ButtonKind::Normal, t).on_click(cx.listener(|mw, _, _, cx| {
                    let k = mw.archive_key_draft.trim().to_string();
                    match keys::parse_public(&k) {
                        Ok(_) => {
                            AppState::update_config(cx, |c| {
                                if !c.archive.public_keys.contains(&k) {
                                    c.archive.public_keys.push(k);
                                }
                            });
                            mw.archive_key_draft.clear();
                            mw.archive_key_error = None;
                        }
                        Err(e) => {
                            // Not the error: it could quote a private key pasted by mistake.
                            log::error!("archive: the typed public key was refused ({} characters)", k.chars().count());
                            mw.archive_key_error = Some(format!("{e:#}"))
                        }
                    }
                    cx.notify();
                }))),
            t,
        ));
        let create_label = if want == KeyKind::PostQuantum { tr("Create a Post-Quantum Key…") } else { tr("Create a Classic Key…") };
        c = c.child(row(
            tr("Create a Key Pair"),
            Some(tr("Makes a new key: the private key is saved only where you choose, the public key is added here. Keep the private key safe: without it, archives locked to this key can't be opened")),
            button("arch-key-new", create_label, ButtonKind::Normal, t).on_click(cx.listener(move |mw, _, _, cx| mw.create_key(want, cx))),
            t,
        ));
        let key_label = key_file.as_ref().map(|p| p.display().to_string()).unwrap_or_else(|| tr("Asked for when needed").to_string());
        c.child(row(
            tr("Private Key for Opening"),
            Some(tr("Used by the Archive viewer to open locked archives (optional)")),
            div()
                .flex()
                .items_center()
                .gap_2()
                .w(px(340.0))
                .max_w_full()
                .child(div().flex_1().min_w_0().truncate().text_xs().text_color(t.text_muted).child(key_label))
                .child(button("arch-key-pick", tr("Choose…"), ButtonKind::Normal, t).on_click(cx.listener(|_, _, _, cx| {
                    cx.spawn(async move |_, cx| {
                        let r = cx.background_spawn(async { crate::ui::dialogs::open_file_dialog(tr("Choose Your Private Key File"), false, false, &[]) }).await;
                        if let Err(e) = &r {
                            cx.update(|cx| crate::pipeline::error(tr("File dialog failed"), e, cx));
                        }
                        if let Ok(Some(f)) = r.map(|v| v.into_iter().next()) {
                            cx.update(|cx| {
                                AppState::update_config(cx, |c| c.archive.key_file = Some(f));
                                cx.refresh_windows();
                            });
                        }
                    })
                    .detach();
                })))
                .when(key_file.is_some(), |d| {
                    d.child(icon_button("close", tr("Clear"), t).size(px(24.0)).on_click(|_, _, cx| {
                        AppState::update_config(cx, |c| c.archive.key_file = None);
                        cx.refresh_windows();
                    }))
                }),
            t,
        ))
    }

    /// Make a key pair, ask where to save the private key, and add the public key.
    fn create_key(&mut self, kind: KeyKind, cx: &mut Context<Self>) {
        let cfg = &AppState::config(cx);
        let captures = [cfg.output.screenshots_dir.clone(), cfg.recording.output_dir.clone()];
        cx.spawn(async move |this, cx| {
            let r = cx
                .background_spawn(async move {
                    let pair = KeyPair::generate(kind);
                    let Some(path) = crate::ui::dialogs::save_file_dialog(tr("Save Your Private Key"), "captare-archive-key.txt", &[(tr("Key File"), &["txt"])])? else {
                        return anyhow::Ok(None);
                    };
                    // Beside the archives it opens, whoever gets those gets the key too.
                    let real = |p: &std::path::Path| p.canonicalize().unwrap_or_else(|_| p.to_path_buf());
                    if let Some(folder) = path.parent().map(real)
                        && captures.iter().any(|c| folder.starts_with(real(c)))
                    {
                        anyhow::bail!("{}", tr("Save the key outside the folders that are archived"));
                    }
                    captare_core::fsutil::atomic_write(&path, pair.identity_file_text().as_bytes(), 0o600)?;
                    // Check the saved file opens before the public key is used.
                    keys::load_identities(&path)?;
                    anyhow::Ok(Some((pair.public, path)))
                })
                .await;
            let _ = this.update(cx, |mw, cx| {
                match r {
                    Ok(Some((public, path))) => {
                        log::info!("archive: new key pair, the private key is in {}", path.display());
                        AppState::update_config(cx, |c| {
                            c.archive.public_keys.push(public);
                            if c.archive.key_file.is_none() {
                                c.archive.key_file = Some(path.clone());
                            }
                        });
                        page_notice(Page::Settings, trf!("Private key saved to {path}. Keep a copy somewhere safe", path = path.display().to_string()), false, cx);
                    }
                    Ok(None) => {}
                    Err(e) => {
                        crate::trail::error("cannot create the archive key", &e);
                        mw.archive_key_error = Some(format!("{e:#}"))
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }
}
