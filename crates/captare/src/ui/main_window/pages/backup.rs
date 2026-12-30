//! Settings → Backup: what to back up, where to, and how often (off until turned on).

use captare_core::config::{BackupInterval, BackupMode};

use super::setting_rows::{Rows, block, card, row, segmented};
use crate::ui::main_window::*;

fn interval_label(i: BackupInterval) -> &'static str {
    match i {
        BackupInterval::Hourly => tr("Hourly"),
        BackupInterval::EverySixHours => tr("Every 6 Hours"),
        BackupInterval::Daily => tr("Daily"),
        BackupInterval::Weekly => tr("Weekly"),
        BackupInterval::Monthly => tr("Monthly"),
    }
}

impl MainWindow {
    /// Whether the backups in the backup folder are still what was written (size and date
    /// against the hashes recorded when they were made; the full checks read them). Looked
    /// at in the background, again at most every 30 seconds while the page is shown.
    fn backup_health_row(&mut self, b: &captare_core::config::BackupSettings, t: &Theme, cx: &mut Context<Self>) -> Option<super::setting_rows::SettingRow> {
        if b.destination.is_some() || !AppState::config(cx).integrity.enabled {
            return None;
        }
        let stale = self.backup_health.as_ref().is_none_or(|(at, f, _, _)| f != &b.folder || at.elapsed() > std::time::Duration::from_secs(30));
        if stale {
            // Marked fresh now, so one look runs at a time.
            let kept = self.backup_health.take().filter(|(_, f, _, _)| f == &b.folder).map(|(_, _, bad, n)| (bad, n)).unwrap_or_default();
            self.backup_health = Some((std::time::Instant::now(), b.folder.clone(), kept.0, kept.1));
            let (folder, hist) = (b.folder.clone(), AppState::get(cx).history.clone());
            let folder_key = folder.clone();
            cx.spawn(async move |this, cx| {
                let found = cx
                    .background_spawn(async move {
                        let names: Vec<String> = std::fs::read_dir(&folder)
                            .map(|d| d.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).filter(|n| crate::backup::is_backup_name(n)).collect())
                            .unwrap_or_default();
                        let h = hist.lock().ok();
                        let bad: Vec<(String, super::super::history::FileState)> = names
                            .iter()
                            .filter_map(|n| {
                                let p = folder.join(n);
                                let rec = h.as_ref().and_then(|h| h.hash_record(&p).ok().flatten());
                                super::super::history::FileState::of(captare_core::history::EntryKind::File, Some(&p), false, rec.as_ref()).map(|s| (n.clone(), s))
                            })
                            .collect();
                        (bad, names.len())
                    })
                    .await;
                let _ = this.update(cx, |mw, cx| {
                    mw.backup_health = Some((std::time::Instant::now(), folder_key, found.0, found.1));
                    cx.notify();
                });
            })
            .detach();
        }
        let (_, _, bad, total) = self.backup_health.as_ref()?;
        if *total == 0 {
            return None;
        }
        let value: gpui::AnyElement = match &bad[..] {
            [] => muted(trn!("{n} backup, intact", "{n} backups, all intact", *total), t).into_any_element(),
            [(name, state), ..] => div()
                .id("backup-health")
                .flex()
                .items_center()
                .gap_1()
                .min_w_0()
                .child(div().flex_none().child(icon("alert", t.warning, 14.0)))
                .child(div().min_w_0().truncate().text_sm().text_color(t.warning).child(if bad.len() == 1 { name.clone() } else { trn!("{n} backup needs a look", "{n} backups need a look", bad.len()) }))
                .tooltip(text_tooltip(state.tip()))
                .into_any_element(),
        };
        Some(row(tr("Backup Health"), Some(tr("Checked against the hash taken when each backup was made")), div().child(value), t))
    }

    pub(in crate::ui::main_window) fn backup_settings(&mut self, t: &Theme, window: &mut Window, cx: &mut Context<Self>) -> Rows {
        let b = AppState::config(cx).backup.clone();
        let ent = cx.entity();
        let refresh = move |cx: &mut App| ent.update(cx, |_, cx| cx.notify());
        let on = crate::ui::motion::fold("set-backup", b.enabled, window, cx);
        let target = {
            let st = AppState::get(cx);
            crate::backup::target_in(&st.config, &st.registry, &st.secrets)
        };
        let place = match &target {
            Some(t) => t.name.clone(),
            None => tr("A Folder").to_string(),
        };
        let mirror = b.mode == BackupMode::Mirror;
        let upload_only = target.as_ref().is_some_and(|t| t.reach == crate::backup::Reach::UploadOnly);
        let public = target.as_ref().is_some_and(|t| t.public);
        // What to know about the destination: set it up, it only uploads, it is public.
        let notes: Vec<(String, bool)> = target
            .iter()
            .flat_map(|t| {
                let mut v = Vec::new();
                if !t.configured {
                    v.push((trf!("{name} isn't set up yet: set it up in Destinations before backing up there", name = t.name), true));
                }
                if t.reach == crate::backup::Reach::UploadOnly {
                    v.push((trf!("{name} can't list or delete files: every backup stays there, and its link is kept in History", name = t.name), false));
                }
                if t.public {
                    v.push((trf!("Anyone with a link can download from {name}, so backups there are always encrypted", name = t.name), false));
                }
                v
            })
            .collect();
        let setup = target.as_ref().filter(|t| !t.configured).map(|t| t.id.clone());
        let folder = b.destination.is_none().then(|| {
            self.bound_text(
                "backup-folder",
                b.folder.display().to_string(),
                "~/Documents/Captare Backups",
                |c, v| c.backup.folder = if v.trim().is_empty() { captare_core::paths::default_backups_dir() } else { captare_core::fsutil::expand_home(v.trim()) },
                window,
                cx,
            )
        });
        let last = if b.last_run > 0 {
            chrono::DateTime::from_timestamp(b.last_run, 0).map(|d| d.with_timezone(&chrono::Local).format("%Y-%m-%d %H:%M").to_string()).unwrap_or_default()
        } else {
            tr("Never").to_string()
        };
        let running = crate::backup::is_running();
        card(Some(tr("Backup")), t)
            .child(row(
                tr("Back Up Automatically"),
                Some(tr("Keep copies of your captures, archives, history and settings in a folder or on a destination. Each backup is one archive, made and checked like the archives above, that opens outside Captare too")),
                self.toggle("backup-on", b.enabled, |c| c.backup.enabled = !c.backup.enabled, t),
                t,
            ))
            .group(on, false, |g| {
                g.child(row(
                    tr("How Often"),
                    None,
                    segmented(
                        "backup-every",
                        &BackupInterval::ALL.map(|i| (i, interval_label(i))),
                        &b.interval,
                        {
                            let r = refresh.clone();
                            move |v, cx| {
                                AppState::update_config(cx, |c| c.backup.interval = v);
                                r(cx);
                            }
                        },
                        t,
                    ),
                    t,
                ))
                .child(row(tr("Last Backup"), None, muted(last.clone(), t), t))
                .children(self.backup_health_row(&b, t, cx))
                .child(row(
                    tr("How to Back Up"),
                    Some(if mirror {
                        tr("A copy of each file, as rsync and rclone keep one: each backup sends only new and changed files, and files deleted here stay in the backup")
                    } else {
                        tr("One archive per backup: a full one every few backups, and only the changes in between")
                    }),
                    segmented(
                        "backup-mode",
                        &[(BackupMode::Archives, tr("Archives")), (BackupMode::Mirror, tr("Copy Each File"))],
                        &b.mode,
                        {
                            let r = refresh.clone();
                            move |v, cx| {
                                AppState::update_config(cx, |c| c.backup.mode = v);
                                r(cx);
                            }
                        },
                        t,
                    ),
                    t,
                ))
                .child(row(tr("Screenshots"), Some(tr("Back up the screenshots folder")), self.toggle("backup-shots", b.include_screenshots, |c| c.backup.include_screenshots = !c.backup.include_screenshots, t), t))
                .child(row(tr("Recordings"), Some(tr("Back up the recordings folder")), self.toggle("backup-recs", b.include_recordings, |c| c.backup.include_recordings = !c.backup.include_recordings, t), t))
                .child(row(tr("Archives"), Some(tr("Back up the archives in those folders, encrypted ones included")), self.toggle("backup-archives", b.include_archives, |c| c.backup.include_archives = !c.backup.include_archives, t), t))
                .child(row(tr("History"), Some(tr("Back up the history and its thumbnails")), self.toggle("backup-history", b.include_history, |c| c.backup.include_history = !c.backup.include_history, t), t))
                .child(row(
                    tr("Settings"),
                    Some(if cfg!(windows) {
                        tr("Back up settings, workflows and custom uploaders. Passwords stay encrypted for this Windows account; custom uploader (.sxcu) files may contain keys")
                    } else if b.encrypt {
                        tr("Back up settings, workflows, custom uploaders and passwords inside the encrypted backup")
                    } else {
                        tr("Back up settings, workflows and custom uploaders. Saved passwords (secrets.toml) are skipped unless backup encryption is turned on; custom uploader (.sxcu) files may contain keys")
                    }),
                    self.toggle("backup-settings", b.include_settings, |c| c.backup.include_settings = !c.backup.include_settings, t),
                    t,
                ))
                .child(row(tr("Back Up To"), Some(tr("A folder (another drive, a USB stick, a network share) or any of your destinations")), self.choice_picker(ChoiceMenu::BackupPlace, place, t, cx), t))
                .children(notes.into_iter().map(|(text, warn)| {
                    div().pl_3().pb_1().text_xs().text_color(if warn { t.warning } else { t.text_muted }).child(soft_wrap(&text))
                }))
                .children(setup.map(|id| {
                    let ent = cx.entity();
                    block(
                        tr("Set Up"),
                        div().flex().pt_1().child(button("backup-setup", tr("Set Up…"), ButtonKind::Normal, t).on_click(move |_, _, cx| {
                            let id = id.clone();
                            ent.update(cx, |mw, cx| {
                                mw.page = Page::Destinations;
                                mw.dest_kind = captare_upload::DataKind::File;
                                mw.configuring = Some(id);
                                cx.notify();
                            })
                        })),
                    )
                }))
                .children(folder.map(|f| row(tr("Backup Folder"), None, div().w(px(300.0)).max_w_full().child(f), t)))
                .when(!mirror && !upload_only, |g| g.child(row(
                    tr("Backups to Keep"),
                    Some(tr("Older ones are deleted, never a full backup that newer ones need")),
                    stepper("backup-keep", b.keep.to_string(), 36.0, false, t, cx, |_, d, shift, cx| {
                        AppState::update_config(cx, |c| c.backup.keep = (c.backup.keep as i64 + d * if shift { 10 } else { 1 }).clamp(1, 1000) as u32);
                        cx.notify();
                    }),
                    t,
                )))
                .when(!mirror, |g| g.child(row(
                    tr("Full Backup Every"),
                    Some(tr("Backups in between hold only what changed since the last full one, with the history and settings whole. 1: every backup is full")),
                    stepper("backup-full", trn!("{n} backup", "{n} backups", b.full_every), 96.0, false, t, cx, |_, d, _, cx| {
                        AppState::update_config(cx, |c| c.backup.full_every = (c.backup.full_every as i64 + d).clamp(1, 100) as u32);
                        cx.notify();
                    }),
                    t,
                )))
                .child(row(
                    tr("Encrypt Backups"),
                    Some(if mirror {
                        tr("Lock backups like archives, with the key or password set under Archive above. Each file is encrypted on its own (name.age) and opens alone with age")
                    } else {
                        tr("Lock backups like archives, with the key or password set under Archive above")
                    }),
                    // Public hosts take only encrypted backups.
                    self.toggle("backup-encrypt", b.encrypt || public, move |c| c.backup.encrypt = public || !c.backup.encrypt, t),
                    t,
                ))
                .child(block(
                    format!("{} {}", tr("Back Up Now"), tr("Open Backup Folder")),
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap_2()
                        .pt_2()
                        .child(icon_text_button("backup-now", "archive", if running { tr("Backing Up…") } else { tr("Back Up Now") }, ButtonKind::Normal, t).when(!running, |d| {
                            d.on_click(|_, _, cx| crate::backup::run(true, cx))
                        }))
                        .when(running, |d| {
                            d.child(button("backup-cancel", tr("Cancel"), ButtonKind::Normal, t).on_click(|_, _, cx| {
                                log::info!("backup: cancel asked for");
                                crate::backup::CANCEL.store(true, std::sync::atomic::Ordering::SeqCst);
                                cx.refresh_windows();
                            }))
                        })
                        .when(b.destination.is_none(), |d| {
                            let dir = b.folder.clone();
                            d.child(icon_text_button("backup-open", "folder", tr("Open Backup Folder"), ButtonKind::Normal, t).on_click(move |_, _, cx| {
                                let d = dir.clone();
                                let open = dir.clone();
                                cx.spawn(async move |cx| {
                                    let _ = cx.background_spawn(async move { std::fs::create_dir_all(&d) }).await;
                                    cx.update(|cx| AppState::get(cx).commands.send(Command::OpenPath { path: open }));
                                })
                                .detach();
                            }))
                        }),
                ))
            })
    }

    /// Where backups go: a folder, or any destination that takes files: first those that can
    /// list and delete (old backups are removed there), then those that only upload, and
    /// public hosts last (choosing one turns encryption on).
    pub(in crate::ui::main_window) fn backup_place_menu(&self, cx: &App) -> Vec<MenuItem> {
        let now = AppState::config(cx).backup.destination.clone();
        let st = AppState::get(cx);
        let all = crate::backup::targets(&st.registry, &st.config, &st.secrets);
        let choose = |id: String, public: bool| {
            move |_: &mut Window, cx: &mut App| {
                let id = id.clone();
                AppState::update_config(cx, |c| {
                    c.backup.destination = Some(id);
                    // Public hosts take only encrypted backups.
                    c.backup.encrypt |= public;
                });
                cx.refresh_windows();
            }
        };
        let item = |t: crate::backup::Target| {
            let on = now.as_deref() == Some(t.id.as_str());
            let mut m = MenuItem::action(t.name.clone(), choose(t.id.clone(), t.public)).checked(on);
            if !t.configured {
                m = m.detail_tone(tr("Not Set Up"), crate::ui::menu::Tone::Muted);
            }
            m
        };
        let mut items = vec![
            MenuItem::action(tr("A Folder"), |_, cx| {
                AppState::update_config(cx, |c| c.backup.destination = None);
                cx.refresh_windows();
            })
            .checked(now.is_none()),
        ];
        let (browse, rest): (Vec<_>, Vec<_>) = all.into_iter().partition(|t| t.reach == crate::backup::Reach::Browse);
        let (private, public): (Vec<_>, Vec<_>) = rest.into_iter().partition(|t| !t.public);
        for (head, group) in [
            (tr("Old Backups Removed"), browse),
            (tr("Every Backup Kept"), private),
            (tr("Public, Always Encrypted"), public),
        ] {
            if !group.is_empty() {
                items.push(MenuItem::header(head));
                items.extend(group.into_iter().map(item));
            }
        }
        items
    }
}
