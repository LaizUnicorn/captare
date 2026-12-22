//! `captare backup`: back up now (the same work as the app's scheduled run), or list the backups.

use std::sync::Mutex;

use anyhow::Context as _;
use captare_core::config::{BackupMode, Secrets};
use captare_core::history::{History, HistoryQuery};
use serde_json::json;

use super::run::{load_config, table, tell_running};
use super::{BackupArgs, BackupCmd, Out};
use crate::backup::Reach;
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

/// "1 new or changed file", "2 new or changed files".
fn files(n: usize) -> String {
    format!("{n} new or changed file{}", if n == 1 { "" } else { "s" })
}

fn date(t: i64) -> String {
    chrono::DateTime::from_timestamp(t, 0).map(|d| d.with_timezone(&chrono::Local).format("%Y-%m-%d %H:%M").to_string()).unwrap_or_default()
}

fn list(cfg: &captare_core::Config, env: &crate::archiving_remote::Env, out: Out) -> anyhow::Result<()> {
    let target = crate::backup::target(cfg, env);
    let place = target.as_ref().map_or_else(|| cfg.backup.folder.display().to_string(), |t| t.name.clone());
    if cfg.backup.mode == BackupMode::Mirror {
        // What was sent there, as remembered.
        let files = crate::backup_mirror::list(cfg, target.as_ref());
        if out.json {
            let v: Vec<_> = files.iter().map(|(n, s)| json!({ "name": n, "bytes": s.size, "sent": s.sent, "link": s.link })).collect();
            out.json(&json!({ "place": place, "folder": crate::backup_mirror::FOLDER, "files": v }));
        } else if files.is_empty() {
            out.info(format!("Nothing has been copied to {place} yet"));
        } else {
            let rows: Vec<[String; 4]> = files.iter().map(|(n, s)| [date(s.sent), human_size(s.size), n.clone(), s.link.clone().unwrap_or_default()]).collect();
            out.info(format!("Files copied to {place} ({}):", crate::backup_mirror::FOLDER));
            table(&["SENT", "SIZE", "FILE", "LINK"], &rows, out);
        }
        return Ok(());
    }
    if target.as_ref().is_some_and(|t| t.reach == Reach::UploadOnly) {
        // Such a destination can't list: the history keeps each backup's link.
        let h = History::open_default().context("opening the history")?;
        let q = HistoryQuery { search: Some(crate::backup::PREFIX.trim().to_string()), limit: 1000, ..HistoryQuery::default() };
        let mut found: Vec<_> = h.query(&q)?.into_iter().filter(|e| e.file_name.starts_with(crate::backup::PREFIX) && e.tags.as_deref() == Some("backup")).collect();
        found.reverse();
        if out.json {
            let v: Vec<_> = found.iter().map(|e| json!({ "name": e.file_name, "size": e.size, "made": e.created.timestamp(), "link": e.url, "host": e.host })).collect();
            out.json(&json!({ "place": place, "backups": v }));
        } else if found.is_empty() {
            out.info(format!("No backups to {place} in the history"));
        } else {
            let rows: Vec<[String; 3]> = found.iter().map(|e| [e.created.format("%Y-%m-%d %H:%M").to_string(), e.size.map(human_size).unwrap_or_default(), e.url.clone().unwrap_or_else(|| e.file_name.clone())]).collect();
            out.info(format!("Backups sent to {place} (from the history):"));
            table(&["MADE", "SIZE", "LINK"], &rows, out);
        }
        return Ok(());
    }
    let r = crate::backup::list(cfg, env);
    save_updated_secrets();
    let (place, kept) = r?;
    // Backups in the folder: whether each is still what was written (size and date against
    // the hash recorded when it was made; a full check reads it, in the app).
    let history = (target.is_none()).then(captare_core::history::History::open_default).and_then(Result::ok);
    let health = |name: &str| -> &'static str {
        let Some(h) = &history else { return "" };
        let p = cfg.backup.folder.join(name);
        let Ok(meta) = std::fs::metadata(&p) else { return "missing" };
        match h.hash_record(&p).ok().flatten().map(|r| r.verdict(&meta)) {
            None => "no hash",
            Some(captare_core::integrity::Verdict::Good) => "ok",
            Some(captare_core::integrity::Verdict::Changed) => "changed",
            Some(captare_core::integrity::Verdict::Corrupt) => "damaged",
        }
    };
    if out.json {
        let v: Vec<_> = kept.iter().map(|k| json!({ "name": k.name, "size": k.size, "made": k.made, "full": k.full, "health": Some(health(&k.name)).filter(|h| !h.is_empty()) })).collect();
        out.json(&json!({ "place": place, "backups": v }));
    } else if kept.is_empty() {
        out.info(format!("No backups in {place}"));
    } else {
        let rows: Vec<[String; 5]> = kept
            .iter()
            .map(|k| [k.made.map(date).unwrap_or_default(), if k.full { "full" } else { "changes" }.into(), k.size.map(human_size).unwrap_or_default(), health(&k.name).into(), k.name.clone()])
            .collect();
        out.info(format!("Backups in {place}:"));
        table(&["MADE", "KIND", "SIZE", "HEALTH", "NAME"], &rows, out);
    }
    Ok(())
}

/// Where backups can go, as the Back Up To menu lists them.
fn destinations(cfg: &captare_core::Config, out: Out) -> anyhow::Result<()> {
    let env = env(cfg);
    let all = crate::backup::targets(&env.registry, cfg, &env.secrets);
    let now = cfg.backup.destination.as_deref();
    if out.json {
        let v: Vec<_> = all
            .iter()
            .map(|t| json!({ "id": t.id, "name": t.name, "removes_old_backups": t.reach == Reach::Browse, "public": t.public, "set_up": t.configured, "chosen": now == Some(t.id.as_str()) }))
            .collect();
        out.json(&v);
        return Ok(());
    }
    let rows: Vec<[String; 4]> = std::iter::once(["".to_string(), if now.is_none() { "*" } else { "" }.to_string(), cfg.backup.folder.display().to_string(), "a folder (unset backup.destination)".to_string()])
        .chain(all.iter().map(|t| {
            let mut notes = vec![if t.reach == Reach::Browse { "old backups removed" } else { "every backup kept" }];
            if t.public {
                notes.push("public: encrypted only");
            }
            if !t.configured {
                notes.push("not set up");
            }
            [t.id.clone(), if now == Some(t.id.as_str()) { "*" } else { "" }.to_string(), t.name.clone(), notes.join(", ")]
        }))
        .collect();
    table(&["ID", "", "NAME", "NOTES"], &rows, out);
    Ok(())
}

pub fn run(a: &BackupArgs, out: Out) -> anyhow::Result<()> {
    let mut cfg = load_config()?;
    match a.cmd {
        Some(BackupCmd::List) => return list(&cfg, &env(&cfg), out),
        Some(BackupCmd::Destinations) => return destinations(&cfg, out),
        None => {}
    }
    let mirror = cfg.backup.mode == BackupMode::Mirror;
    if a.full {
        cfg.backup.last_full = 0;
    }
    let env = env(&cfg);
    let target = crate::backup::target(&cfg, &env);
    let place = target.as_ref().map_or_else(|| cfg.backup.folder.display().to_string(), |t| t.name.clone());
    let history = Mutex::new(History::open_default().context("opening the history")?);
    if a.dry_run {
        if let Err(e) = crate::backup::check(&cfg, &env) {
            out.info(format!("Note: {e:#}"));
        }
        let (full, unchanged, files) = if mirror {
            let (files, unchanged) = crate::backup_mirror::plan(&cfg, &history, target.as_ref(), a.full)?;
            (false, unchanged, files)
        } else {
            let (full, files) = crate::backup::plan(&cfg, &history)?;
            (full, 0, files)
        };
        let bytes: u64 = files.iter().map(|f| f.1).sum();
        if out.json {
            let v: Vec<_> = files.iter().map(|(name, size)| json!({ "name": name, "bytes": size })).collect();
            if mirror {
                out.json(&json!({ "mode": "copy_each_file", "place": &place, "files": v, "bytes": bytes, "unchanged": unchanged }));
            } else {
                out.json(&json!({ "mode": "archives", "full": full, "place": &place, "files": v, "bytes": bytes }));
            }
        } else if files.is_empty() && unchanged == 0 {
            // Copying each file has no full backups to compare with.
            out.info(crate::backup::nothing_to_back_up(&cfg.backup, full || mirror));
        } else {
            for (name, size) in &files {
                out.line(format!("{name} ({})", human_size(*size)));
            }
            if mirror {
                out.info(format!("A backup now would copy {} ({}) to {place}; {unchanged} already there", self::files(files.len()), human_size(bytes)));
            } else {
                out.info(format!("A backup now would be {}: {} files, {}, to {place}", kind(full), files.len(), human_size(bytes)));
            }
        }
        return Ok(());
    }
    let lock = crate::backup::lock(&cfg, &Secrets::load())?;
    if mirror {
        out.info(format!("Copying new and changed files to {place}…"));
    } else {
        out.info(format!("Backing up ({}) to {place}…", kind(crate::backup::needs_full(&cfg))));
    }
    let r = crate::backup::run_blocking_with(&cfg, lock, &history, &env, chrono::Local::now(), a.full);
    save_updated_secrets();
    let s = r?;
    // Noted in the settings as the app notes its own runs, so the schedule counts this one.
    let mut saved = load_config()?;
    crate::backup::record(&mut saved, &s);
    saved.save().context("saving when the backup was made")?;
    tell_running(Command::ReloadConfig);
    if out.json {
        out.json(&json!({
            "mode": if s.mirror { "copy_each_file" } else { "archives" },
            "name": s.name,
            "place": s.place,
            "full": s.full,
            "files": s.files,
            "unchanged": s.unchanged,
            "bytes_before": s.bytes_in,
            "bytes_after": s.bytes_out,
            "removed": s.removed,
            "link": s.link,
        }));
    } else if s.mirror {
        out.line(format!("Copied {} to {} ({} → {}); {} already there", files(s.files), s.place, human_size(s.bytes_in), human_size(s.bytes_out), s.unchanged));
    } else {
        out.line(format!("{} in {}: {} files, {} → {}", s.name, s.place, s.files, human_size(s.bytes_in), human_size(s.bytes_out)));
        if let Some(link) = &s.link {
            out.line(link);
        }
        if s.removed > 0 {
            out.info(format!("Removed {} older backup{}", s.removed, if s.removed == 1 { "" } else { "s" }));
        }
    }
    Ok(())
}
