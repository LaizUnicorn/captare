//! Settings → Backup: what to back up, where to, and how often (off until turned on).

use captare_core::config::BackupInterval;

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
    pub(in crate::ui::main_window) fn backup_settings(&mut self, t: &Theme, window: &mut Window, cx: &mut Context<Self>) -> Rows {
        let b = AppState::config(cx).backup.clone();
        let ent = cx.entity();
        let refresh = move |cx: &mut App| ent.update(cx, |_, cx| cx.notify());
        let on = crate::ui::motion::fold("set-backup", b.enabled, window, cx);
        let place = match &b.destination {
            Some(id) => AppState::get(cx).registry.get(id).map(|u| u.name()).unwrap_or_else(|| id.clone()),
            None => tr("A Folder").to_string(),
        };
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
                .child(row(tr("Screenshots"), Some(tr("Back up the screenshots folder")), self.toggle("backup-shots", b.include_screenshots, |c| c.backup.include_screenshots = !c.backup.include_screenshots, t), t))
                .child(row(tr("Recordings"), Some(tr("Back up the recordings folder")), self.toggle("backup-recs", b.include_recordings, |c| c.backup.include_recordings = !c.backup.include_recordings, t), t))
                .child(row(tr("Archives"), Some(tr("Back up the archives in those folders, encrypted ones included")), self.toggle("backup-archives", b.include_archives, |c| c.backup.include_archives = !c.backup.include_archives, t), t))
                .child(row(tr("History"), Some(tr("Back up the history and its thumbnails")), self.toggle("backup-history", b.include_history, |c| c.backup.include_history = !c.backup.include_history, t), t))
                .child(row(
                    tr("Settings"),
                    Some(tr("Back up settings, workflows and custom uploaders. Passwords and keys stay encrypted for this computer")),
                    self.toggle("backup-settings", b.include_settings, |c| c.backup.include_settings = !c.backup.include_settings, t),
                    t,
                ))
                .child(row(tr("Back Up To"), Some(tr("A folder (another drive, a USB stick, a network share) or one of your destinations")), self.choice_picker(ChoiceMenu::BackupPlace, place, t, cx), t))
                .children(folder.map(|f| row(tr("Backup Folder"), None, div().w(px(300.0)).max_w_full().child(f), t)))
                .child(row(
                    tr("Backups to Keep"),
                    Some(tr("Older ones are deleted, never a full backup that newer ones need")),
                    stepper("backup-keep", b.keep.to_string(), 36.0, false, t, cx, |_, d, shift, cx| {
                        AppState::update_config(cx, |c| c.backup.keep = (c.backup.keep as i64 + d * if shift { 10 } else { 1 }).clamp(1, 1000) as u32);
                        cx.notify();
                    }),
                    t,
                ))
                .child(row(
                    tr("Full Backup Every"),
                    Some(tr("Backups in between hold only what changed since the last full one, with the history and settings whole. 1: every backup is full")),
                    stepper("backup-full", trn!("{n} backup", "{n} backups", b.full_every), 96.0, false, t, cx, |_, d, _, cx| {
                        AppState::update_config(cx, |c| c.backup.full_every = (c.backup.full_every as i64 + d).clamp(1, 100) as u32);
                        cx.notify();
                    }),
                    t,
                ))
                .child(row(
                    tr("Encrypt Backups"),
                    Some(tr("Lock backups like archives, with the key or password set under Archive above")),
                    self.toggle("backup-encrypt", b.encrypt, |c| c.backup.encrypt = !c.backup.encrypt, t),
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
                        .when(b.destination.is_none(), |d| {
                            let dir = b.folder.clone();
                            d.child(icon_text_button("backup-open", "folder", tr("Open Backup Folder"), ButtonKind::Normal, t).on_click(move |_, _, cx| {
                                let _ = captare_core::fsutil::ensure_private_dir(&dir);
                                AppState::get(cx).commands.send(Command::OpenPath { path: dir.clone() });
                            }))
                        }),
                ))
            })
    }

    /// Where backups go: a folder, or a destination that can list, upload into a folder and delete.
    pub(in crate::ui::main_window) fn backup_place_menu(&self, cx: &App) -> Vec<MenuItem> {
        let now = AppState::config(cx).backup.destination.clone();
        let st = AppState::get(cx);
        let dests = crate::archiving_remote::usable(&st.registry, &st.config, &st.secrets);
        std::iter::once(
            MenuItem::action(tr("A Folder"), |_, cx| {
                AppState::update_config(cx, |c| c.backup.destination = None);
                cx.refresh_windows();
            })
            .checked(now.is_none()),
        )
        .chain(dests.into_iter().map(|(id, name)| {
            let on = now.as_deref() == Some(id.as_str());
            MenuItem::action(name, move |_, cx| {
                let id = id.clone();
                AppState::update_config(cx, |c| c.backup.destination = Some(id));
                cx.refresh_windows();
            })
            .checked(on)
        }))
        .collect()
    }
}
