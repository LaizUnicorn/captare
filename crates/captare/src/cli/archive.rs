//! `captare archive`: pack old captures now (the same work as the app's daily run), list
//! the archives and take files out of them, as the Archive viewer does.

use std::io::{BufRead as _, IsTerminal as _};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use anyhow::{Context as _, anyhow, bail};
use captare_core::config::Secrets;
use captare_core::history::{ArchiveSummary, History, RemoteArchive};
use captare_tools::archive::{self, Locked, SecretString, Unlock};
use serde_json::json;

use super::run::table;
use super::{ArchiveArgs, ArchiveCmd, Out, path_text, usage};
use crate::ui::widgets::human_size;

/// "1 file", "2 files".
fn count(n: usize, what: &str) -> String {
    format!("{n} {what}{}", if n == 1 { "" } else { "s" })
}

/// Keep tokens a destination refreshed while archiving.
fn save_updated_secrets() {
    let updated = captare_upload::browse::take_updated_secrets();
    if updated.is_empty() {
        return;
    }
    match crate::headless::store_updated_secrets(&updated) {
        Ok(()) => super::run::tell_running(crate::command::Command::ReloadSecrets),
        Err(e) => log::error!("{e:#}"),
    }
}

pub fn run(a: &ArchiveArgs, out: Out) -> anyhow::Result<()> {
    match &a.cmd {
        Some(ArchiveCmd::List { files, search }) => return list(*files || search.is_some(), search.as_deref(), out),
        Some(ArchiveCmd::Extract { archive, files, output, password_stdin, key }) => return extract(archive, files, output.as_deref(), *password_stdin, key.as_deref(), out),
        None => {}
    }
    let mut cfg = super::run::load_config()?;
    if let Some(days) = a.older_than {
        if days == 0 {
            bail!("--older-than must be at least 1 day");
        }
        cfg.archive.older_than_days = days;
    }
    if a.dry_run {
        let groups = crate::archiving::plan(&crate::archiving::roots(&cfg), cfg.archive.older_than_days, &Mutex::new(open_history()?))?;
        if out.json {
            let v: Vec<_> = groups
                .iter()
                .map(|g| json!({ "folder": path_text(&g.dir), "archive": g.stem, "files": g.members.iter().map(|m| path_text(&m.path)).collect::<Vec<_>>(), "bytes": g.bytes() }))
                .collect();
            out.json(&v);
        } else if groups.is_empty() {
            out.info("Nothing is old enough to archive");
        } else {
            for g in &groups {
                out.line(format!("{} ({}, {})", g.dir.join(&g.stem).display(), count(g.members.len(), "file"), crate::ui::widgets::human_size(g.bytes())));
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
            "not_deleted": s.not_deleted,
            "too_large": s.too_large,
            "bytes_before": s.bytes_in,
            "bytes_after": s.bytes_out,
            "errors": s.errors,
        }));
    } else if s.archives == 0 && s.files + s.kept + s.not_deleted + s.too_large == 0 && s.errors.is_empty() {
        out.info("Nothing is old enough to archive");
    } else if s.archives > 0 {
        out.line(format!(
            "Archived {} into {}: {} → {}",
            count(s.files, "file"),
            count(s.archives, "archive"),
            crate::ui::widgets::human_size(s.bytes_in),
            crate::ui::widgets::human_size(s.bytes_out)
        ));
    } else if s.files > 0 {
        out.line(format!("Deleted {}, archived before", count(s.files, "file")));
    }
    if !out.json {
        for (n, what) in [(s.kept, "changed after packing and kept"), (s.not_deleted, "archived but not deleted; the next run tries again"), (s.too_large, "too large to archive on the destination")] {
            if n > 0 {
                out.info(format!("{} {what}", count(n, "file")));
            }
        }
    }
    save_updated_secrets();
    if !s.errors.is_empty() {
        bail!("{}", s.errors.join("\n"));
    }
    Ok(())
}

fn open_history() -> anyhow::Result<History> {
    History::open_default().context("opening the history")
}

/// Where an archive is, for display: its path, or its name and destination.
fn where_is(a: &ArchiveSummary, env: &crate::archiving_remote::Env) -> String {
    match &a.remote {
        Some(r) => format!("{} on {}", a.archive.display(), env.name(&r.dest)),
        None => a.archive.display().to_string(),
    }
}

fn env() -> anyhow::Result<crate::archiving_remote::Env> {
    let cfg = super::run::load_config()?;
    Ok(crate::archiving_remote::Env { registry: std::sync::Arc::new(captare_upload::Registry::load(&cfg)), config: cfg, secrets: Secrets::load() })
}

fn list(files: bool, search: Option<&str>, out: Out) -> anyhow::Result<()> {
    let h = open_history()?;
    if files {
        if let Some(q) = search
            && let Some(e) = captare_core::search::Search::new(q).problem()
        {
            bail!("the pattern {q} has a mistake: {e}");
        }
        let found = h.archived_files(search)?;
        log::debug!("{} archived files found", found.len());
        if out.json {
            let v: Vec<_> = found
                .iter()
                .map(|f| json!({ "file": f.member, "kind": f.kind.as_str(), "bytes": f.size, "modified": f.modified.to_rfc3339(), "archive": path_text(&f.archive), "destination": f.remote.as_ref().map(|r| &r.dest), "history_id": f.history_id }))
                .collect();
            out.json(&v);
        } else if found.is_empty() {
            out.info(if search.is_some() { "No archived file matches" } else { "Nothing has been archived" });
        } else {
            let rows: Vec<[String; 4]> = found
                .iter()
                .map(|f| [f.modified.format("%Y-%m-%d %H:%M").to_string(), human_size(f.size), f.member.clone(), f.archive.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()])
                .collect();
            table(&["MODIFIED", "SIZE", "FILE", "ARCHIVE"], &rows, out);
        }
        return Ok(());
    }
    let all = h.archive_summaries()?;
    drop(h);
    let env = env()?;
    if out.json {
        let v: Vec<_> = all
            .iter()
            .map(|a| {
                let here = a.remote.is_none();
                let packed = if here { std::fs::metadata(&a.archive).ok().map(|m| m.len()) } else { a.remote.as_ref().and_then(|r| r.size) };
                json!({ "archive": path_text(&a.archive), "destination": a.remote.as_ref().map(|r| &r.dest), "files": a.files, "bytes": a.bytes, "packed": packed, "encrypted": encrypted(a), "missing": here && !a.archive.is_file() })
            })
            .collect();
        out.json(&v);
    } else if all.is_empty() {
        out.info("Nothing has been archived");
    } else {
        let rows: Vec<[String; 5]> = all
            .iter()
            .map(|a| {
                let locked = if encrypted(a) == Some(true) { "encrypted" } else { "" };
                let (packed, note) = match &a.remote {
                    Some(r) => (r.size, locked),
                    None => match std::fs::metadata(&a.archive) {
                        Err(_) => (None, "missing"),
                        Ok(m) => (Some(m.len()), locked),
                    },
                };
                [a.files.to_string(), human_size(a.bytes), packed.map(human_size).unwrap_or_default(), note.to_string(), where_is(a, &env)]
            })
            .collect();
        table(&["FILES", "SIZE", "PACKED", "NOTE", "ARCHIVE"], &rows, out);
    }
    Ok(())
}

/// Whether an archive is encrypted: read from its header on this computer, by its name
/// (`.age`) on a destination, as the Stats view tells it. `None`: it can't be read.
fn encrypted(a: &ArchiveSummary) -> Option<bool> {
    match &a.remote {
        Some(r) => Some([r.path.clone(), a.archive.to_string_lossy().into_owned()].iter().any(|n| n.to_ascii_lowercase().ends_with(".age"))),
        None => archive::locked(&a.archive).ok().map(|l| l != Locked::No),
    }
}

/// The archive `name` means: a file, or one the history knows by its path or file name.
fn find_archive(name: &str) -> anyhow::Result<(PathBuf, Option<RemoteArchive>)> {
    let as_path = Path::new(name);
    if as_path.is_file() {
        return Ok((as_path.to_path_buf(), None));
    }
    let all = open_history()?.archive_summaries()?;
    let file_name = |a: &ArchiveSummary| a.archive.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let exact: Vec<&ArchiveSummary> = all.iter().filter(|a| a.archive == as_path).collect();
    let found = if exact.is_empty() { all.iter().filter(|a| file_name(a).eq_ignore_ascii_case(name)).collect() } else { exact };
    match &found[..] {
        [] => Err(usage(format!("no archive named {name} (see `captare archive list`)"))),
        [a] => {
            if a.remote.is_none() && !a.archive.is_file() {
                bail!("{} is gone from this computer (moved or deleted)", a.archive.display());
            }
            Ok((a.archive.clone(), a.remote.clone()))
        }
        many => Err(usage(format!(
            "{} archives are named {name}; give the path of one:\n{}",
            many.len(),
            many.iter().map(|a| format!("  {}", a.archive.display())).collect::<Vec<_>>().join("\n")
        ))),
    }
}

fn read_password() -> anyhow::Result<SecretString> {
    if std::io::stdin().is_terminal() {
        return Err(usage("--password-stdin reads the password from standard input: pipe it in (`captare archive extract … --password-stdin < file`)"));
    }
    let mut line = String::new();
    std::io::Read::take(std::io::stdin().lock(), 4096).read_line(&mut line)?;
    let pw = line.trim_end_matches(['\r', '\n']).to_string();
    if pw.is_empty() {
        bail!("no password on standard input");
    }
    Ok(SecretString::from(pw))
}

/// Where the password or key file that was tried came from.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Given {
    No,
    /// On the command line.
    Here,
    /// In Settings → Archive.
    Saved,
}

/// Explain what a locked archive needs, from the command line.
fn explain_locked(e: anyhow::Error, password: Given, key: Given) -> anyhow::Error {
    match archive::locked_out(&e) {
        Some(Locked::Password) => match password {
            Given::Here => anyhow!("the password doesn't open this archive"),
            Given::Saved => anyhow!("the password saved in Settings → Archive doesn't open this archive: pipe the right one in with --password-stdin"),
            Given::No => anyhow!("this archive is locked with a password: pipe it in with --password-stdin"),
        },
        Some(Locked::Key) => match key {
            Given::Here => e.context("the key file doesn't open this archive"),
            Given::Saved => e.context("the key file chosen in Settings → Archive doesn't open this archive: give the right one with --key FILE"),
            Given::No => anyhow!("this archive is locked with a key: give your private key file with --key FILE"),
        },
        _ => e,
    }
}

fn extract(name: &str, wanted: &[String], output: Option<&Path>, password_stdin: bool, key: Option<&Path>, out: Out) -> anyhow::Result<()> {
    let cfg = super::run::load_config()?;
    let secrets = Secrets::load();
    let password = if password_stdin { Some(read_password()?) } else { secrets.get(crate::archiving::PASSWORD_KEY).filter(|p| !p.is_empty()).map(|p| SecretString::from(p.to_string())) };
    if let Some(k) = key
        && !k.is_file()
    {
        return Err(usage(format!("no key file {}", k.display())));
    }
    let given = |here: bool, saved: bool| if here { Given::Here } else if saved { Given::Saved } else { Given::No };
    let (pw, k) = (given(password_stdin, password.is_some()), given(key.is_some(), cfg.archive.key_file.is_some()));
    let unlock = Unlock { password, key_file: key.map(Path::to_path_buf).or_else(|| cfg.archive.key_file.clone()) };
    let dest = match output {
        Some(d) => d.to_path_buf(),
        None => std::env::current_dir()?,
    };
    // Found first: a mistyped name makes no folder.
    let (path, remote) = find_archive(name)?;
    std::fs::create_dir_all(&dest).with_context(|| format!("creating {}", dest.display()))?;
    // Decrypted and downloaded copies stay in a folder of this run's own, removed after.
    let scratch = crate::archiving::scratch_dir().join(format!("{}{}", crate::archiving::CLI_SCRATCH, std::process::id()));
    captare_core::fsutil::ensure_private_dir(&scratch)?;
    struct Cleanup(Vec<PathBuf>);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            for p in &self.0 {
                let _ = if p.is_dir() { std::fs::remove_dir_all(p) } else { std::fs::remove_file(p) };
            }
        }
    }
    let _cleanup = Cleanup(vec![scratch.clone()]);
    let local = match &remote {
        Some(r) => {
            let env = env()?;
            out.info(format!("Downloading {} from {}…", path.display(), env.name(&r.dest)));
            // Into this run's own folder: the app's copy of it (which the Archive viewer
            // may be using) is left alone.
            let dir = scratch.join("download");
            captare_core::fsutil::ensure_private_dir(&dir)?;
            let name = path.file_name().map(|n| captare_core::fsutil::sanitize_file_name(&n.to_string_lossy())).filter(|n| !n.is_empty()).unwrap_or_else(|| "archive".into());
            let copy = dir.join(name);
            let downloaded = env.download(r, &copy);
            let updated = captare_upload::browse::take_updated_secrets();
            if !updated.is_empty()
                && let Err(e) = crate::headless::store_updated_secrets(&updated)
            {
                log::error!("{e:#}");
            }
            downloaded?;
            copy
        }
        None => path.clone(),
    };
    // A file encrypted on its own (a mirror backup's `photo.png.age`): decrypt it.
    if archive::is_single_file(&local) {
        if !wanted.is_empty() {
            return Err(usage(format!("{} is one encrypted file, not an archive: give no file names", path.display())));
        }
        let made = archive::decrypt_file(&local, &unlock, &dest).map_err(|e| explain_locked(e, pw, k))?;
        if out.json {
            out.json(&[path_text(&made)]);
        } else {
            out.line(made.display());
        }
        return Ok(());
    }
    if wanted.is_empty() {
        let (folder, n) = archive::extract_all(&local, &unlock, &scratch, &dest).map_err(|e| explain_locked(e, pw, k))?;
        if out.json {
            out.json(&json!({ "folder": path_text(&folder), "files": n }));
        } else {
            out.info(format!("Took {n} file{} out of {}", if n == 1 { "" } else { "s" }, path.display()));
            out.line(folder.display());
        }
        return Ok(());
    }
    let members = archive::list(&local, &unlock, &scratch).map_err(|e| explain_locked(e, pw, k))?;
    let mut made = Vec::new();
    for w in wanted {
        let exact = members.iter().find(|(m, _)| m == w);
        let by_name: Vec<&String> = members.iter().map(|(m, _)| m).filter(|m| m.rsplit('/').next() == Some(w.as_str())).collect();
        let member = match (exact, &by_name[..]) {
            (Some((m, _)), _) => m,
            (None, [m]) => *m,
            (None, []) => bail!("{w} isn't in {} (see `captare archive list --files`)", path.display()),
            (None, many) => return Err(usage(format!("{} files in {} are named {w}; give one in full: {}", many.len(), path.display(), many.iter().map(|m| m.as_str()).collect::<Vec<_>>().join(", ")))),
        };
        made.push(archive::extract(&local, member, &unlock, &scratch, &dest).map_err(|e| explain_locked(e, pw, k))?);
    }
    if out.json {
        out.json(&made.iter().map(|p| path_text(p)).collect::<Vec<_>>());
    } else {
        for p in &made {
            out.line(p.display());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_locked_archive_says_which_password_or_key_failed() {
        let pw = |given: Given| explain_locked(anyhow!(archive::WRONG_PASSWORD), given, Given::No).to_string();
        assert_eq!(pw(Given::Here), "the password doesn't open this archive");
        assert!(pw(Given::Saved).contains("saved in Settings") && pw(Given::Saved).contains("--password-stdin"), "{}", pw(Given::Saved));
        assert!(pw(Given::No).contains("pipe it in"));
        let key = |given: Given| format!("{:#}", explain_locked(anyhow!(archive::NEEDS_KEY), Given::No, given));
        assert!(key(Given::No).contains("--key FILE"));
        assert!(key(Given::Saved).contains("chosen in Settings"), "{}", key(Given::Saved));
        assert_eq!(explain_locked(anyhow!("disk full"), Given::Saved, Given::Saved).to_string(), "disk full", "other errors stay");
    }
}
