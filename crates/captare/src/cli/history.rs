//! `captare history …` - read straight from the history database (no app needed).

use std::io::{BufRead, IsTerminal, Write};

use anyhow::{Context, anyhow, bail};
use captare_core::history::{EntryKind, History, HistoryEntry, HistoryQuery};
use serde::Serialize;

use super::run::table;
use super::{EntryKindArg, HistoryCmd, Out, usage};
use crate::headless;

fn open() -> anyhow::Result<History> {
    History::open_default().context("opening the history")
}

fn kind(k: EntryKindArg) -> EntryKind {
    match k {
        EntryKindArg::Image => EntryKind::Image,
        EntryKindArg::Video => EntryKind::Video,
        EntryKindArg::Text => EntryKind::Text,
        EntryKindArg::File => EntryKind::File,
        EntryKindArg::Url => EntryKind::Url,
    }
}

fn get(h: &History, id: i64) -> anyhow::Result<HistoryEntry> {
    h.get(id)?.ok_or_else(|| anyhow!("no history entry {id} (see `captare history list`)"))
}

pub fn run(cmd: &HistoryCmd, out: Out) -> anyhow::Result<()> {
    let h = open()?;
    match cmd {
        HistoryCmd::List { limit, kind: k, host, favorites } => {
            let q = HistoryQuery { kind: k.map(kind), host: host.clone(), favorites_only: *favorites, limit: (*limit).max(1), ..HistoryQuery::default() };
            print_list(&h.query(&q)?, out);
        }
        HistoryCmd::Search { query, limit } => {
            if let Some(e) = captare_core::search::Search::new(query).problem() {
                bail!("the pattern {query} has a mistake: {e}");
            }
            let q = HistoryQuery { search: Some(query.clone()), limit: (*limit).max(1), ..HistoryQuery::default() };
            print_list(&h.query(&q)?, out);
        }
        HistoryCmd::Show { id } => {
            let e = get(&h, *id)?;
            if out.json {
                out.json(&e);
            } else {
                for (k, v) in fields(&e) {
                    out.line(format!("{k}: {v}"));
                }
            }
        }
        HistoryCmd::Open { id, url, folder } => {
            let e = get(&h, *id)?;
            if *url {
                let u = e.best_url().ok_or_else(|| anyhow!("entry {id} has no link"))?;
                if !crate::pipeline::url_like(u) {
                    bail!("entry {id}'s link is not an http(s) link");
                }
                captare_capture::portal::open_uri(u)?;
            } else {
                let p = e.file_path.clone().ok_or_else(|| anyhow!("entry {id} has no file (try --url)"))?;
                if !p.exists() {
                    bail!("{} no longer exists", p.display());
                }
                if let Ok(c) = super::run::load_config() {
                    crate::app::set_file_manager(&c.general.file_manager);
                }
                if *folder { captare_capture::portal::open_directory(&p)? } else { captare_capture::portal::open_path(&p)? }
            }
        }
        HistoryCmd::CopyUrl { id } => {
            let e = get(&h, *id)?;
            let u = e.best_url().ok_or_else(|| anyhow!("entry {id} has no link"))?.to_string();
            super::clipboard::copy(captare_capture::clipboard::Payload::Text(u.clone()))?;
            if out.json {
                out.json(&serde_json::json!({ "id": id, "url": u }));
            } else {
                out.line(u);
            }
        }
        HistoryCmd::Delete { id } => {
            get(&h, *id)?;
            h.delete(*id)?;
            log::info!("history entry {id} removed");
            let _ = std::fs::remove_file(headless::thumbnail_path(*id));
            out.info(format!("Removed history entry {id} (the file itself is kept)"));
        }
        HistoryCmd::Clear { yes } => {
            let n = h.count()?;
            if n == 0 {
                out.info("The history is already empty");
                return Ok(());
            }
            if !yes && !confirm(&format!("Remove all {n} history entries and their thumbnails? Your files and uploads are kept. [y/N] "))? {
                return Err(super::Exit::Cancelled.into());
            }
            h.clear()?;
            headless::remove_all_thumbnails();
            log::info!("history cleared: {n} entries removed");
            out.info(format!("Removed {n} history entries"));
        }
    }
    Ok(())
}

/// Ask on the terminal; refuses when there is none (scripts pass `--yes`).
fn confirm(question: &str) -> anyhow::Result<bool> {
    if !std::io::stdin().is_terminal() {
        return Err(usage("not asking without a terminal: add --yes to confirm"));
    }
    eprint!("{question}");
    std::io::stderr().flush()?;
    let mut answer = String::new();
    std::io::stdin().lock().read_line(&mut answer)?;
    Ok(matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes"))
}

#[derive(Serialize)]
struct Fields<'a> {
    #[serde(flatten)]
    entry: &'a HistoryEntry,
}

fn fields(e: &HistoryEntry) -> Vec<(&'static str, String)> {
    let mut v =
        vec![("id", e.id.to_string()), ("kind", e.kind.as_str().to_string()), ("created", e.created.format("%Y-%m-%d %H:%M:%S").to_string()), ("name", e.file_name.clone())];
    let mut opt = |k: &'static str, s: Option<String>| {
        if let Some(s) = s {
            v.push((k, s));
        }
    };
    opt("file", e.file_path.as_ref().map(|p| p.display().to_string()));
    opt("url", e.url.clone());
    opt("short url", e.short_url.clone());
    opt("thumbnail url", e.thumbnail_url.clone());
    opt("deletion url", e.deletion_url.clone());
    opt("host", e.host.clone());
    opt("size", e.width.zip(e.height).map(|(w, h)| format!("{w}×{h}")));
    opt("bytes", e.size.map(|s| s.to_string()));
    opt("tags", e.tags.clone());
    if e.favorite {
        v.push(("favorite", "yes".into()));
    }
    v
}

fn print_list(entries: &[HistoryEntry], out: Out) {
    log::debug!("{} history entries found", entries.len());
    if out.json {
        let v: Vec<Fields> = entries.iter().map(|entry| Fields { entry }).collect();
        return out.json(&v);
    }
    let rows: Vec<[String; 5]> = entries
        .iter()
        .map(|e| {
            let target = e.best_url().map(str::to_string).or_else(|| e.file_path.as_ref().map(|p| p.display().to_string())).unwrap_or_default();
            [e.id.to_string(), e.created.format("%Y-%m-%d %H:%M").to_string(), e.kind.as_str().to_string(), e.file_name.clone(), target]
        })
        .collect();
    table(&["ID", "DATE", "KIND", "NAME", "LINK / FILE"], &rows, out);
}
