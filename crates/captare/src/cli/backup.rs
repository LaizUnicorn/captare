//! `captare backup`: back up now (the same work as the app's scheduled run), or list the backups.

use std::sync::Mutex;

use anyhow::Context as _;
use captare_core::config::Secrets;
use captare_core::history::History;
use serde_json::json;

use super::run::{load_config, table, tell_running};
use super::{BackupArgs, BackupCmd, Out};
use crate::command::Command;
use crate::ui::widgets::human_size;

fn env(cfg: &captare_core::Config) -> crate::archiving_remote::Env {
    crate::archiving_remote::Env { registry: std::sync::Arc::new(captare_upload::Registry::load(cfg)), config: cfg.clone(), secrets: Secrets::load() }
}

/// Keep tokens a destination refreshed meanwhile.
fn save_updated_secrets() {
    let updated = captare_upload::browse::take_updated_secrets();
    if updated.is_empty() {
        return;
    }
    match crate::headless::store_updated_secrets(&updated) {
        Ok(()) => tell_running(Command::ReloadSecrets),
        Err(e) => log::error!("{e:#}"),
    }
}

fn kind(full: bool) -> &'static str {
    if full { "full" } else { "changes since the last full backup" }
}

pub fn run(a: &BackupArgs, out: Out) -> anyhow::Result<()> {
    let mut cfg = load_config()?;
    if let Some(BackupCmd::List) = a.cmd {
        let env = env(&cfg);
        let r = crate::backup::list(&cfg, &env);
        save_updated_secrets();
        let (place, kept) = r?;
        if out.json {
            out.json(&json!({ "place": place, "backups": kept }));
        } else if kept.is_empty() {
            out.info(format!("No backups in {place}"));
        } else {
            let rows: Vec<[String; 4]> = kept
                .iter()
                .map(|k| {
                    let made = k.made.and_then(|t| chrono::DateTime::from_timestamp(t, 0)).map(|d| d.with_timezone(&chrono::Local).format("%Y-%m-%d %H:%M").to_string()).unwrap_or_default();
                    [made, if k.full { "full" } else { "changes" }.into(), k.size.map(human_size).unwrap_or_default(), k.name.clone()]
                })
                .collect();
            out.info(format!("Backups in {place}:"));
            table(&["MADE", "KIND", "SIZE", "NAME"], &rows, out);
        }
        return Ok(());
    }
    if a.full {
        cfg.backup.last_full = 0;
    }
    let env = env(&cfg);
    let place = match &cfg.backup.destination {
        Some(id) => env.name(id),
        None => cfg.backup.folder.display().to_string(),
    };
    let history = Mutex::new(History::open_default().context("opening the history")?);
    if a.dry_run {
        let (full, files) = crate::backup::plan(&cfg, &history)?;
        let bytes: u64 = files.iter().map(|f| f.1).sum();
        if out.json {
            let v: Vec<_> = files.iter().map(|(name, size)| json!({ "name": name, "bytes": size })).collect();
            out.json(&json!({ "full": full, "place": &place, "files": v, "bytes": bytes }));
        } else if files.is_empty() {
            out.info("Nothing to back up: choose what to back up in Settings → Backup");
        } else {
            for (name, size) in &files {
                out.line(format!("{name} ({})", human_size(*size)));
            }
            out.info(format!("A backup now would be {}: {} files, {}, to {}", kind(full), files.len(), human_size(bytes), place));
        }
        return Ok(());
    }
    let lock = crate::backup::lock(&cfg, &Secrets::load())?;
    out.info(format!("Backing up ({}) to {}…", kind(crate::backup::next_is_full(&cfg.backup)), place));
    let r = crate::backup::run_blocking(&cfg, lock, &history, &env, chrono::Local::now());
    save_updated_secrets();
    let s = r?;
    // Noted in the settings as the app notes its own runs, so the schedule counts this one.
    let mut saved = load_config()?;
    crate::backup::record(&mut saved, &s);
    saved.save().context("saving when the backup was made")?;
    tell_running(Command::ReloadConfig);
    if out.json {
        out.json(&json!({
            "name": s.name,
            "place": s.place,
            "full": s.full,
            "files": s.files,
            "bytes_before": s.bytes_in,
            "bytes_after": s.bytes_out,
            "removed": s.removed,
        }));
    } else {
        out.line(format!("{} in {}: {} files, {} → {}", s.name, s.place, s.files, human_size(s.bytes_in), human_size(s.bytes_out)));
        if s.removed > 0 {
            out.info(format!("Removed {} older backup{}", s.removed, if s.removed == 1 { "" } else { "s" }));
        }
    }
    Ok(())
}
