//! `captare archive`: pack old captures now (the same work as the app's daily run).

use std::sync::Mutex;

use anyhow::bail;
use captare_core::config::Secrets;
use captare_core::history::History;
use serde_json::json;

use super::{ArchiveArgs, Out};

/// Keep tokens a destination refreshed while archiving.
fn save_updated_secrets() {
    let updated = captare_upload::browse::take_updated_secrets();
    if updated.is_empty() {
        return;
    }
    let mut secrets = Secrets::load();
    for (k, v) in updated {
        secrets.set(k, v);
    }
    if let Err(e) = secrets.save() {
        log::error!("saving secrets: {e}");
    }
}

pub fn run(a: &ArchiveArgs, out: Out) -> anyhow::Result<()> {
    let mut cfg = super::run::load_config()?;
    if let Some(days) = a.older_than {
        if days == 0 {
            bail!("--older-than must be at least 1 day");
        }
        cfg.archive.older_than_days = days;
    }
    if a.dry_run {
        let groups = captare_tools::archive::plan(&crate::archiving::roots(&cfg), cfg.archive.older_than_days);
        if out.json {
            let v: Vec<_> = groups
                .iter()
                .map(|g| json!({ "folder": g.dir, "archive": g.stem, "files": g.members.iter().map(|m| &m.path).collect::<Vec<_>>(), "bytes": g.bytes() }))
                .collect();
            out.json(&v);
        } else if groups.is_empty() {
            out.info("Nothing is old enough to archive");
        } else {
            for g in &groups {
                out.line(format!("{} ({} files, {})", g.dir.join(&g.stem).display(), g.members.len(), crate::ui::widgets::human_size(g.bytes())));
            }
        }
        return Ok(());
    }
    let lock = crate::archiving::lock(&cfg, &Secrets::load())?;
    let history = Mutex::new(History::open_default()?);
    let quiet = out.quiet || out.json;
    let secrets = Secrets::load();
    let env = crate::archiving_remote::Env { registry: std::sync::Arc::new(captare_upload::Registry::load(&cfg)), config: cfg.clone(), secrets };
    let s = crate::archiving::run_blocking(&cfg, lock, &history, Some(&env), &|name| {
        if !quiet {
            eprintln!("Archiving {name}…");
        }
    });
    if out.json {
        out.json(&json!({
            "archives": s.archives,
            "files": s.files,
            "kept": s.kept,
            "bytes_before": s.bytes_in,
            "bytes_after": s.bytes_out,
            "errors": s.errors,
        }));
    } else if s.archives == 0 && s.errors.is_empty() {
        out.info("Nothing is old enough to archive");
    } else if s.archives > 0 {
        out.line(format!(
            "Archived {} files into {} archives: {} → {}",
            s.files,
            s.archives,
            crate::ui::widgets::human_size(s.bytes_in),
            crate::ui::widgets::human_size(s.bytes_out)
        ));
    }
    save_updated_secrets();
    if !s.errors.is_empty() {
        bail!("{}", s.errors.join("\n"));
    }
    Ok(())
}
