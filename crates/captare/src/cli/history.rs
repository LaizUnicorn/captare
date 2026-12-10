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
        HistoryCmd::Stats => stats(&h, out)?,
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

/// What the Stats view shows, in the terminal.
fn stats(h: &History, out: Out) -> anyhow::Result<()> {
    let st = h.stats()?;
    let archives = crate::archiving::ArchiveStats::of(&h.archive_summaries()?);
    let mut busiest = st.by_day.clone();
    busiest.sort_by(|a, b| b.1.cmp(&a.1).then(b.0.cmp(&a.0)));
    busiest.truncate(5);
    if out.json {
        let pairs = |v: &[(String, u64)]| v.iter().map(|(k, n)| serde_json::json!({ "name": k, "entries": n })).collect::<Vec<_>>();
        let kinds: Vec<(String, u64)> = st.by_kind.iter().map(|(k, n)| (k.as_str().to_string(), *n)).collect();
        out.json(&serde_json::json!({
            "entries": st.total,
            "bytes": st.total_size,
            "first_day": st.by_day.first().map(|d| d.0.to_string()),
            "last_day": st.by_day.last().map(|d| d.0.to_string()),
            "active_days": st.by_day.len(),
            "by_kind": pairs(&kinds),
            "by_host": pairs(&st.by_host),
            "by_extension": pairs(&st.by_extension),
            "by_day": st.by_day.iter().map(|(d, n)| serde_json::json!({ "day": d.to_string(), "entries": n })).collect::<Vec<_>>(),
            "archives": archives,
        }));
        return Ok(());
    }
    let size = crate::ui::widgets::human_size;
    out.line(format!("Entries: {} ({})", st.total, size(st.total_size)));
    if let (Some(first), Some(last)) = (st.by_day.first(), st.by_day.last()) {
        out.line(format!("From {} to {}, on {} days", first.0, last.0, st.by_day.len()));
    }
    let section = |title: &str, rows: Vec<(String, u64)>| {
        if rows.is_empty() {
            return;
        }
        out.line("");
        out.line(format!("{title}:"));
        let w = rows.iter().map(|r| r.0.chars().count()).max().unwrap_or(0);
        for (k, n) in rows.into_iter().take(10) {
            out.line(format!("  {k:<w$}  {n}"));
        }
    };
    section("By kind", st.by_kind.iter().map(|(k, n)| (k.as_str().to_string(), *n)).collect());
    section("By host", st.by_host.clone());
    section("By file type", st.by_extension.clone());
    section("Busiest days", busiest.iter().map(|(d, n)| (d.to_string(), *n)).collect());
    if let Some(a) = archives {
        out.line("");
        out.line("Archives:");
        out.line(format!("  {} archives, {} files: {} packed into {}", a.archives, a.files, size(a.bytes), size(a.packed)));
        for (n, what) in [(a.encrypted, "encrypted"), (a.on_destinations, "on destinations"), (a.missing, "missing from this computer")] {
            if n > 0 {
                out.line(format!("  {n} {what}"));
            }
        }
    }
    Ok(())
}
