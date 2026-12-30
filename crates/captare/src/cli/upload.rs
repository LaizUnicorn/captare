//! `captare upload`, `captare shorten`, `captare destinations list` - without the app.

use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use anyhow::{Context, anyhow, bail};
use captare_core::config::{ImportMetadata, Secrets, UploadSettings};
use captare_core::history::History;
use captare_core::{Config, TaskSettings, fsutil};
use captare_upload::{DataKind, Registry, UploadData, UploadResult};
use serde::Serialize;

use super::run::{load_config, table, task_for, tell_running};
use super::{Cli, DestinationsCmd, Out, ShortenArgs, UploadArgs, is_dash, read_stdin, usage};
use crate::command::Command;
use crate::headless::{self, Uploads};
use crate::import::{self, Prepared};

/// Largest standard-input upload.
const MAX_STDIN: u64 = 1024 * 1024 * 1024;
/// Largest text upload (`--text`).
const MAX_TEXT: u64 = 16 * 1024 * 1024;

#[derive(Debug, Default, Serialize, PartialEq)]
pub struct Uploaded {
    /// What was uploaded: the file, or `-` for standard input.
    pub input: String,
    pub destination: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub short_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thumbnail_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub deletion_url: Option<String>,
    pub host: String,
    /// Private metadata was removed before uploading.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub metadata_removed: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub history_id: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl Uploaded {
    pub fn best(&self) -> Option<&str> {
        self.short_url.as_deref().or(self.url.as_deref())
    }
}

/// What to do with image metadata on the command line: the flags win; "Ask" cannot ask
/// here, so it removes metadata (the safe choice; `--keep-metadata` keeps it).
pub fn strip_metadata(mode: ImportMetadata, strip_flag: bool, keep_flag: bool) -> bool {
    if keep_flag {
        false
    } else if strip_flag {
        true
    } else {
        mode != ImportMetadata::Keep
    }
}

/// One input to upload.
enum Input {
    File(PathBuf),
    /// Standard input, saved to a private temporary file under this name.
    Stdin(PathBuf),
}

/// Everything an upload run needs, loaded once.
pub struct Env {
    pub config: Config,
    pub task: TaskSettings,
    pub secrets: Secrets,
    pub registry: Registry,
    pub history: std::sync::Mutex<History>,
}

impl Env {
    pub fn load(workflow: Option<&str>) -> anyhow::Result<Env> {
        let config = load_config()?;
        let task = task_for(&config, workflow)?;
        // The workflow's own upload settings, where it has them.
        let config = config.with_task(&task);
        Ok(Env {
            task,
            secrets: Secrets::load(),
            registry: Registry::load(&config),
            history: std::sync::Mutex::new(History::open_default().context("opening the history")?),
            config,
        })
    }
}

/// Options of one upload run (independent of clap, for tests).
#[derive(Debug, Default, Clone)]
pub struct UploadOptions {
    pub destination: Option<String>,
    pub text: bool,
    pub shorten: bool,
    /// `--name` named standard input: it keeps that name ("Random File Names" is for
    /// names nobody chose).
    pub stdin_named: bool,
}

/// Upload files (already prepared for metadata) and record them in history. Errors of
/// single files are reported in their result; the others still go.
pub fn upload_files(env: &Env, files: &[(String, Prepared, bool)], opts: &UploadOptions, progress: &(dyn Fn(u64, u64) + Sync), out: Out) -> Vec<Uploaded> {
    let cancel = AtomicBool::new(false);
    let ups = Uploads { registry: &env.registry, config: &env.config, secrets: &env.secrets, settings: &env.config.upload, progress, cancel: &cancel };
    let typed = UploadSettings { random_file_name: false, ..env.config.upload.clone() };
    let named_ups = Uploads { settings: &typed, ..ups };
    let mut results = Vec::new();
    log::info!("{} file(s) to upload{}", files.len(), opts.destination.as_ref().map(|d| format!(" to {d}")).unwrap_or_default());
    // Named by the pattern like in the app; the counter is the app's, so it isn't moved on here.
    let u = &env.config.upload;
    let by_pattern = (u.name_files_by_pattern && !u.random_file_name && !opts.text).then(|| {
        let own: Vec<String> = files.iter().map(|(_, f, _)| f.original.file_name().unwrap_or_default().to_string_lossy().into_owned()).collect();
        headless::names_by_pattern(&env.task.filename_template, &own, env.config.output.auto_increment)
    });
    for (i, (input, f, removed)) in files.iter().enumerate() {
        let mut res = Uploaded { input: input.clone(), metadata_removed: *removed, ..Uploaded::default() };
        let r = (|| -> anyhow::Result<()> {
            let named = input == "-" && opts.stdin_named;
            let ups = if named { &named_ups } else { &ups };
            let mut typed_text = None;
            let (kind, mut entry, data) = if opts.text {
                let text = read_text(&f.path)?;
                typed_text = Some(text.clone());
                let (entry, mut data) = headless::text_upload(text, &env.config.upload);
                // The text goes up under the name --name gave it, not a time stamp.
                if named
                    && let (UploadData::Text { name, .. }, Some(n)) = (&mut data, f.original.file_name())
                {
                    *name = n.to_string_lossy().into_owned();
                }
                (DataKind::Text, entry, data)
            } else {
                let plan = headless::plan_file(&f.path, &f.original)?;
                let data = match &by_pattern {
                    Some(names) if input != "-" => plan.data.renamed(names[i].clone()),
                    _ => plan.data,
                };
                (plan.kind, plan.entry, data)
            };
            // Standard input was saved to a temporary file that is gone after the upload:
            // history keeps its name only, not a path that leads nowhere.
            if input == "-" {
                entry.file_path = None;
            }
            // Text is saved as a file, as in the app.
            let to = opts.destination.clone().unwrap_or_else(|| headless::destination_of(&env.task, kind, data.name()));
            if opts.text
                && input == "-"
                && !headless::secret_text(&to)
                && let Some(text) = &typed_text
                && let Some(e) = headless::save_text(&env.config, &env.task, &headless::next_name(&env.config), &env.history, text, &mut entry)
            {
                out.info(format!("captare: saving the text failed: {e:#}"));
            }
            // An explicit --destination is used alone; the workflow's own gets its fallbacks.
            let explicit = opts.destination.is_some();
            let dest = opts.destination.clone().unwrap_or_else(|| headless::destination_of(&env.task, kind, data.name()));
            anyhow::ensure!(!dest.is_empty(), captare_upload::NoUploader);
            res.destination = dest.clone();
            out.info(format!("Uploading {input} to {dest}…"));
            let sent = if explicit {
                ups.upload(&dest, &data)
            } else {
                ups.upload_for(&env.task, kind, &data)
            };
            // A percentage left by a failed try is cleared before anything else is printed.
            progress(0, 0);
            // Refreshed sign-ins are kept whether or not the upload worked. Not being able to
            // save them doesn't undo an upload.
            if let Err(e) = persist_secrets(sent.as_ref().ok()) {
                log::info!("the refreshed sign-in was not saved: {e:#}");
                out.info(format!("captare: {e:#}"));
            }
            let mut r = sent?;
            if let Some(w) = &r.warning {
                out.info(format!("captare: {input} is uploaded, but {w}"));
            }
            if opts.shorten
                && r.short_url.is_none()
                && let Some(u) = r.url.clone()
            {
                match shorten_with_fallbacks(env, ups, &u) {
                    Ok(s) => r.short_url = Some(s.url),
                    Err(e) => {
                        log::info!("shortening failed, the full link is used: {e:#}");
                        out.info(format!("captare: shortening failed (the full link is used): {e:#}"))
                    }
                }
            }
            headless::fill_urls(&mut entry, &r);
            res.history_id = headless::record_history(&env.history, &env.config.history, &entry, None);
            set_result(&mut res, r);
            Ok(())
        })();
        f.cleanup();
        if let Err(e) = r {
            res.error = Some(format!("{e:#}"));
        }
        results.push(res);
    }
    results
}

fn set_result(res: &mut Uploaded, r: UploadResult) {
    res.url = r.url;
    res.short_url = r.short_url;
    res.thumbnail_url = r.thumbnail_url;
    res.deletion_url = r.deletion_url;
    res.host = r.host;
}

/// Shorten with the task's shortener, then its fallbacks.
fn shorten_with_fallbacks(env: &Env, ups: &Uploads, url: &str) -> anyhow::Result<captare_upload::ShortLink> {
    let chain = headless::upload_chain(&env.registry, &env.config, &env.secrets, &env.task, DataKind::Url, &env.task.url_shortener);
    headless::shorten_through(&chain, &|| ups.cancel.load(Ordering::Relaxed), &mut |d, _| ups.shorten(d, url))
}

/// Save the secrets changed by an upload (`None`: it failed).
fn persist_secrets(r: Option<&UploadResult>) -> anyhow::Result<()> {
    let mut updated = captare_upload::browse::take_updated_secrets();
    updated.extend(r.iter().flat_map(|r| r.updated_secrets.clone()));
    if !updated.is_empty() {
        headless::store_updated_secrets(&updated)?;
        tell_running(Command::ReloadSecrets);
    }
    Ok(())
}

fn read_text(p: &Path) -> anyhow::Result<String> {
    use std::io::Read;
    let f = std::fs::File::open(p).with_context(|| format!("opening {}", p.display()))?;
    let mut buf = Vec::new();
    f.take(MAX_TEXT + 1).read_to_end(&mut buf)?;
    if buf.len() as u64 > MAX_TEXT {
        bail!("text larger than {} MiB", MAX_TEXT >> 20);
    }
    let text = captare_upload::decode_text(buf).with_context(|| p.display().to_string())?;
    if text.trim().is_empty() {
        bail!("nothing to upload (empty text)");
    }
    Ok(text)
}

/// A private directory for standard input saved before uploading; removed afterwards.
struct StdinDir(PathBuf);

impl Drop for StdinDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// File name for data from standard input: `--name`, else `stdin.<ext>` (sniffed).
fn stdin_name(name: Option<&str>, data: &[u8], text: bool) -> String {
    if let Some(n) = name {
        let n = fsutil::sanitize_file_name(n);
        if !n.is_empty() {
            return n;
        }
    }
    let ext = if text {
        "txt"
    } else {
        match image::guess_format(data) {
            Ok(f) => f.extensions_str().first().copied().unwrap_or("bin"),
            Err(_) if std::str::from_utf8(data).is_ok() => "txt",
            Err(_) => "bin",
        }
    };
    format!("stdin.{ext}")
}

pub fn upload(cli: &Cli, a: &UploadArgs, out: Out) -> anyhow::Result<()> {
    let mut inputs = Vec::new();
    let mut stdin_dir = None;
    let files: Vec<PathBuf> = if a.files.is_empty() { vec![PathBuf::from("-")] } else { a.files.clone() };
    if files.iter().filter(|f| is_dash(f)).count() > 1 {
        return Err(usage("standard input (`-`) can only be read once"));
    }
    if a.name.is_some() && !files.iter().any(|f| is_dash(f)) {
        return Err(usage("--name names data from standard input (`-`)"));
    }
    let env = Env::load(cli.workflow.as_deref())?;
    for f in &files {
        if is_dash(f) {
            let data = read_stdin(if a.text { MAX_TEXT } else { MAX_STDIN })?;
            if data.is_empty() {
                bail!("nothing to upload (standard input is empty)");
            }
            let dir = captare_core::paths::runtime_dir().join("cli");
            fsutil::ensure_private_dir(&dir)?;
            let dir = dir.join(format!("{:016x}", rand::random::<u64>()));
            fsutil::ensure_private_dir(&dir)?;
            // Removed also when the data can't be written (a full disk).
            stdin_dir = Some(StdinDir(dir.clone()));
            let p = dir.join(stdin_name(a.name.as_deref(), &data, a.text));
            let mut file = fsutil::create_private_file(&p)?;
            std::io::Write::write_all(&mut file, &data)?;
            inputs.push(Input::Stdin(p));
        } else {
            let p = std::path::absolute(f)?;
            if p.is_dir() {
                // A folder uploads the files in it, like the app's Upload Folder.
                let (files, total) = headless::expand_folders(std::slice::from_ref(&p), headless::FOLDER_UPLOAD_LIMIT);
                if files.is_empty() {
                    bail!("{} has no files", f.display());
                }
                log::info!("folder {}: {} of {total} files", p.display(), files.len());
                if total > files.len() {
                    eprintln!("captare: {}: uploading the first {} of {total} files", f.display(), files.len());
                }
                inputs.extend(files.into_iter().map(Input::File));
                continue;
            }
            if !std::fs::metadata(&p).is_ok_and(|m| m.is_file()) {
                bail!("{} is not a file", f.display());
            }
            inputs.push(Input::File(p));
        }
    }

    let strip = !a.text && strip_metadata(env.config.general.import_metadata, a.strip_metadata, a.keep_metadata);
    let names: Vec<String> = inputs
        .iter()
        .map(|i| match i {
            Input::File(p) => p.display().to_string(),
            Input::Stdin(_) => "-".into(),
        })
        .collect();
    let scanned: Vec<(PathBuf, Option<captare_image::metadata::Report>)> = inputs
        .into_iter()
        .map(|i| {
            let p = match i {
                Input::File(p) | Input::Stdin(p) => p,
            };
            let r = if a.text { None } else { import::scan(&p) };
            (p, r)
        })
        .collect();
    for ((_, r), n) in scanned.iter().zip(&names) {
        if let Some(r) = r {
            if strip {
                // One that couldn't be checked is not uploaded, and reported below.
                if !r.unchecked {
                    out.info(format!("Removing {} from {n} before uploading (the original is not changed; --keep-metadata keeps it)", r.summary()));
                }
            } else if r.only_unchecked() {
                out.info(format!("Note: {n} could not be checked for metadata and is uploaded as it is"));
            } else {
                out.info(format!("Note: {n} contains {} and is uploaded with it", r.summary()));
            }
        }
    }
    let given: Vec<(PathBuf, String)> = scanned.iter().map(|(p, _)| p.clone()).zip(names.iter().cloned()).collect();
    let (prepared, failed) = import::resolve(scanned, strip);
    // `resolve` keeps the order of the files it could prepare; match them to names.
    let mut named = Vec::new();
    for f in prepared {
        let input = names.iter().find(|n| *n == &f.original.display().to_string()).cloned().unwrap_or_else(|| "-".into());
        let removed = f.path != f.original;
        named.push((input, f, removed));
    }

    let tty = std::io::stderr().is_terminal() && !out.quiet;
    let last = AtomicU64::new(u64::MAX);
    let progress = |done: u64, total: u64| {
        if !tty {
            return;
        }
        match progress_step(last.load(Ordering::Relaxed), done, total) {
            (_, None) => {}
            (shown, Some(s)) => {
                last.store(shown, Ordering::Relaxed);
                eprint!("{s}");
            }
        }
    };
    let opts = UploadOptions { destination: a.destination.clone(), text: a.text, shorten: a.shorten, stdin_named: a.name.is_some() };
    let mut results = upload_files(&env, &named, &opts, &progress, out);
    drop(stdin_dir);
    for f in failed {
        let (input, e) = split_failed(&f, &given);
        results.push(Uploaded { input, error: Some(format!("could not remove metadata, not uploaded (--keep-metadata uploads it as it is): {e}")), ..Uploaded::default() });
    }

    // The links are printed also when they can't be copied.
    let mut copied = Ok(());
    if a.clipboard {
        let links: Vec<&str> = results.iter().filter_map(Uploaded::best).collect();
        if !links.is_empty() {
            copied = super::clipboard::copy(captare_capture::clipboard::Payload::Text(links.join("\n")));
        }
    }
    if out.json {
        out.json(&results);
    } else {
        for r in &results {
            if let Some(u) = r.best() {
                out.line(u);
            }
        }
    }
    let errors: Vec<String> = results.iter().filter_map(|r| r.error.as_ref().map(|e| format!("{}: {e}", r.input))).collect();
    if errors.is_empty() { copied } else { Err(anyhow!(errors.join("\n"))) }
}

/// What the percentage line shows next, after `last` (`u64::MAX`: nothing shown): the
/// percentage to remember and what to print, if anything. `(0, 0)` (a retry, the end of a
/// file's upload, a failure) clears a percentage still on the line, so the next message
/// doesn't run on after it.
fn progress_step(last: u64, done: u64, total: u64) -> (u64, Option<String>) {
    const CLEAR: &str = "\r    \r";
    if total == 0 {
        return if last == u64::MAX { (last, None) } else { (u64::MAX, Some(CLEAR.into())) };
    }
    let pct = (done.saturating_mul(100) / total).min(100);
    if pct == last {
        (last, None)
    } else if pct == 100 {
        (u64::MAX, Some(CLEAR.into()))
    } else {
        (pct, Some(format!("\r{pct:>3}%")))
    }
}

/// A file `import::resolve` couldn't clean is named "path: error": the input as it was given
/// (`-` for standard input, not its temporary file) and the error alone.
fn split_failed(failed: &str, given: &[(PathBuf, String)]) -> (String, String) {
    given
        .iter()
        .find_map(|(p, name)| failed.strip_prefix(&format!("{}: ", p.display())).map(|e| (name.clone(), e.to_string())))
        .unwrap_or_else(|| (failed.to_string(), failed.to_string()))
}

pub fn shorten(cli: &Cli, a: &ShortenArgs, out: Out) -> anyhow::Result<()> {
    for u in &a.urls {
        if !crate::pipeline::url_like(u) {
            return Err(usage(format!("`{u}` is not an http(s) link")));
        }
    }
    captare_core::logs::hide_values(a.urls.iter().map(String::as_str));
    let env = Env::load(cli.workflow.as_deref())?;
    let dest = a.destination.clone().unwrap_or_else(|| env.task.url_shortener.clone());
    let cancel = AtomicBool::new(false);
    let noop = |_: u64, _: u64| {};
    let ups = Uploads { registry: &env.registry, config: &env.config, secrets: &env.secrets, settings: &env.config.upload, progress: &noop, cancel: &cancel };
    // Each link is shortened on its own: one that fails doesn't lose the others' results.
    let results: Vec<anyhow::Result<captare_upload::ShortLink>> = a
        .urls
        .iter()
        .map(|u| {
            // An explicit --destination is used alone.
            let r = if a.destination.is_some() { ups.shorten(&dest, u) } else { shorten_with_fallbacks(&env, &ups, u) };
            r.with_context(|| format!("shortening {u} with {dest}"))
        })
        .collect();
    // Refreshed sign-ins (e.g. Bitly OAuth) are kept whether or not shortening worked.
    if let Err(e) = persist_secrets(None) {
        log::info!("the refreshed sign-in was not saved: {e:#}");
        out.info(format!("captare: {e:#}"));
    }
    // In History as the app's Shorten URL keeps them.
    for (u, r) in a.urls.iter().zip(&results) {
        if let Ok(s) = r {
            let id = if s.uploader.is_empty() { dest.as_str() } else { s.uploader.as_str() };
            let name = env.registry.get(id).map(|u| u.name()).unwrap_or_else(|| id.to_string());
            let mut entry = headless::url_entry(u, s, &name);
            if let Some(e) = headless::save_link(&env.config, &env.task, &headless::next_name(&env.config), &env.history, &s.url, &mut entry) {
                out.info(format!("captare: saving the link failed: {e:#}"));
            }
            headless::record_history(&env.history, &env.config.history, &entry, None);
        }
    }
    let short: Vec<&str> = results.iter().filter_map(|r| r.as_ref().ok().map(|s| s.url.as_str())).collect();
    let copied = if a.clipboard && !short.is_empty() { super::clipboard::copy(captare_capture::clipboard::Payload::Text(short.join("\n"))) } else { Ok(()) };
    if out.json {
        out.json(&shorten_json(&a.urls, &results, &dest));
    } else {
        for s in &short {
            out.line(s);
        }
    }
    let errors: Vec<String> = results.iter().filter_map(|r| r.as_ref().err().map(|e| format!("{e:#}"))).collect();
    if errors.is_empty() { copied } else { Err(anyhow!(errors.join("\n"))) }
}

/// `--json` for shortening: one object per link given, in order, with its short link or
/// its error.
fn shorten_json(urls: &[String], results: &[anyhow::Result<captare_upload::ShortLink>], dest: &str) -> Vec<serde_json::Value> {
    urls.iter()
        .zip(results)
        .map(|(u, r)| match r {
            Ok(s) => serde_json::json!({ "url": u, "short_url": s.url, "destination": dest }),
            Err(e) => serde_json::json!({ "url": u, "destination": dest, "error": format!("{e:#}") }),
        })
        .collect()
}

#[derive(Debug, Serialize)]
struct DestinationOut {
    id: String,
    name: String,
    kinds: Vec<&'static str>,
    configured: bool,
    /// The kinds of data this is the default destination for.
    default_for: Vec<&'static str>,
}

fn kind_name(k: DataKind) -> &'static str {
    match k {
        DataKind::Image => "image",
        DataKind::Text => "text",
        DataKind::File => "file",
        DataKind::Url => "url",
    }
}

pub fn destinations(cli: &Cli, cmd: &DestinationsCmd, out: Out) -> anyhow::Result<()> {
    let DestinationsCmd::List { kind, configured } = cmd;
    let config = load_config()?;
    let task = task_for(&config, cli.workflow.as_deref())?;
    let secrets = Secrets::load();
    let registry = Registry::load(&config);
    let list: Vec<DestinationOut> = registry
        .all()
        .iter()
        .filter(|u| kind.is_none_or(|k| u.kinds().contains(&k.data_kind())))
        .map(|u| {
            let id = u.id();
            let default_for =
                [DataKind::Image, DataKind::Text, DataKind::File, DataKind::Url].into_iter().filter(|k| headless::destination(&task, *k) == id).map(kind_name).collect();
            DestinationOut {
                configured: u.is_configured(&config.uploader_options(&id), &secrets),
                name: u.name(),
                kinds: u.kinds().into_iter().map(kind_name).collect(),
                default_for,
                id,
            }
        })
        .filter(|d| !configured || d.configured)
        .collect();
    if out.json {
        out.json(&list);
    } else {
        let rows: Vec<[String; 5]> =
            list.iter().map(|d| [d.id.clone(), d.name.clone(), d.kinds.join(","), if d.configured { "yes".into() } else { "no".into() }, d.default_for.join(",")]).collect();
        table(&["ID", "NAME", "KINDS", "SET UP", "DEFAULT FOR"], &rows, out);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn metadata_choice_is_safe_by_default() {
        use ImportMetadata as M;
        assert!(strip_metadata(M::Ask, false, false), "Ask cannot ask on the command line: strip");
        assert!(strip_metadata(M::Strip, false, false));
        assert!(!strip_metadata(M::Keep, false, false));
        assert!(!strip_metadata(M::Ask, false, true));
        assert!(!strip_metadata(M::Strip, false, true));
        assert!(strip_metadata(M::Keep, true, false));
    }

    #[test]
    fn files_that_could_not_be_cleaned_are_named_as_given() {
        let given = vec![(PathBuf::from("/a/x.jpg"), "/a/x.jpg".to_string()), (PathBuf::from("/run/cli/1/stdin.jpg"), "-".to_string())];
        assert_eq!(split_failed("/a/x.jpg: damaged", &given), ("/a/x.jpg".into(), "damaged".into()));
        assert_eq!(split_failed("/run/cli/1/stdin.jpg: damaged", &given), ("-".into(), "damaged".into()));
        assert_eq!(split_failed("odd", &given), ("odd".into(), "odd".into()));
    }

    #[test]
    fn stdin_names() {
        assert_eq!(stdin_name(None, b"\x89PNG\r\n\x1a\n....", false), "stdin.png");
        assert_eq!(stdin_name(None, b"hello", false), "stdin.txt");
        assert_eq!(stdin_name(None, &[0xff, 0x00, 0xfe], false), "stdin.bin");
        assert_eq!(stdin_name(None, &[0xff, 0x00], true), "stdin.txt");
        assert_eq!(stdin_name(Some("../../x.png"), b"", false), fsutil::sanitize_file_name("../../x.png"));
        assert!(!stdin_name(Some("../../x.png"), b"", false).contains('/'));
    }

    /// End to end without the app: a JPEG with GPS data is cleaned, uploaded to a
    /// custom uploader (captare-upload's local mock server), shortened, and recorded in
    /// history; a text upload goes to the text destination; a failing upload is reported
    /// without stopping the batch.
    #[test]
    fn headless_upload_against_mock_server() {
        use captare_upload::mock::{Reply, serve};
        let (base, rx) = serve(6, |r| {
            if r.path.starts_with("/short") {
                Reply::ok("https://s.example/q\n")
            } else if r.path.starts_with("/fail") {
                Reply { status: 500, headers: vec![], body: r#"{"error":"server on fire"}"#.into() }
            } else {
                Reply::ok(r#"{"link":"https://i.example/abc","del":"https://i.example/del/abc"}"#)
            }
        });
        let host = |name: &str, kinds: &str, path: &str| {
            let json = format!(
                r#"{{"Version":"15.0.0","Name":"{name}","DestinationType":"{kinds}","RequestMethod":"POST","RequestURL":"{base}{path}","Body":"MultipartFormData","FileFormName":"file","URL":"{{json:link}}","DeletionURL":"{{json:del}}","ErrorMessage":"{{json:error}}"}}"#
            );
            captare_upload::sxcu::parse(&json).unwrap()
        };
        let shortener = captare_upload::sxcu::parse(&format!(
            r#"{{"Version":"15.0.0","Name":"Short","DestinationType":"URLShortener","RequestMethod":"GET","RequestURL":"{base}/short","Parameters":{{"url":"{{input}}"}}}}"#
        ))
        .unwrap();
        let registry = Registry::new(vec![host("Mock", "ImageUploader, TextUploader, FileUploader", "/up"), host("Broken", "FileUploader", "/fail"), shortener]);
        let mut config = Config::default();
        config.upload.allow_insecure_http = true;
        config.upload.timeout_secs = 10;
        let task = TaskSettings {
            image_destination: "custom:Mock".into(),
            text_destination: "custom:Mock".into(),
            file_destination: "custom:Mock".into(),
            url_shortener: "custom:Short".into(),
            ..TaskSettings::default()
        };
        let env = Env { config, task, secrets: Secrets::default(), registry, history: std::sync::Mutex::new(History::open_in_memory().unwrap()) };

        // A real JPEG carrying an EXIF GPS block.
        let dir = tempfile::tempdir().unwrap();
        let photo = dir.path().join("photo.jpg");
        let with_gps = import::jpeg_with_gps();
        std::fs::write(&photo, &with_gps).unwrap();
        assert!(import::scan(&photo).is_some_and(|r| r.gps), "test image must carry GPS data");
        let note = dir.path().join("note.txt");
        std::fs::write(&note, "hello from the CLI").unwrap();

        let (prepared, failed) = import::resolve(vec![(photo.clone(), import::scan(&photo)), (note.clone(), None)], strip_metadata(ImportMetadata::Ask, false, false));
        assert!(failed.is_empty());
        let files: Vec<(String, Prepared, bool)> = prepared.into_iter().map(|p| (p.original.display().to_string(), p.clone(), p.path != p.original)).collect();
        assert!(files[0].2, "the photo is sent as a clean copy");
        let clean_copy = files[0].1.path.clone();
        let out = Out { json: true, quiet: true };
        let opts = UploadOptions { shorten: true, ..UploadOptions::default() };
        let res = upload_files(&env, &files, &opts, &|_, _| {}, out);
        assert_eq!(res.len(), 2);
        for r in &res {
            assert_eq!(r.error, None, "{r:?}");
            assert_eq!(r.url.as_deref(), Some("https://i.example/abc"));
            assert_eq!(r.short_url.as_deref(), Some("https://s.example/q"));
            assert_eq!(r.best(), Some("https://s.example/q"));
            assert_eq!(r.deletion_url.as_deref(), Some("https://i.example/del/abc"));
        }
        assert!(res[0].metadata_removed);
        assert!(!clean_copy.exists(), "the clean copy is removed after sending");
        assert_eq!(std::fs::read(&photo).unwrap(), with_gps, "the original is never changed");

        // What the server received: the photo without its GPS block, then the text file.
        let photo_req = rx.recv().unwrap();
        let _short = rx.recv().unwrap();
        assert!(photo_req.path.starts_with("/up"));
        let body = &photo_req.body;
        assert!(body.windows(2).any(|w| w == b"\xff\xd8"), "the JPEG was sent");
        assert!(!body.windows(6).any(|w| w == b"Exif\0\0"), "EXIF must not be uploaded");
        let text_req = rx.recv().unwrap();
        assert!(String::from_utf8_lossy(&text_req.body).contains("hello from the CLI"));

        // History: both uploads, with their links and the user's file names.
        let h = env.history.lock().unwrap();
        let entries = h.query(&Default::default()).unwrap();
        assert_eq!(entries.len(), 2);
        assert!(entries.iter().any(|e| e.file_name == "photo.jpg" && e.file_path.as_deref() == Some(photo.as_path()) && e.short_url.as_deref() == Some("https://s.example/q")));
        drop(h);

        // A failing destination is reported per file.
        let opts = UploadOptions { destination: Some("custom:Broken".into()), ..UploadOptions::default() };
        let bin = dir.path().join("x.bin");
        std::fs::write(&bin, [1u8, 2, 3]).unwrap();
        let files = vec![("x.bin".to_string(), Prepared { path: bin.clone(), original: bin }, false)];
        let res = upload_files(&env, &files, &opts, &|_, _| {}, out);
        assert!(res[0].error.as_deref().is_some_and(|e| e.contains("server on fire")), "{res:?}");
    }

    /// Data from standard input is recorded by name only: its temporary file is removed.
    #[test]
    fn stdin_uploads_record_no_path() {
        use captare_upload::mock::{Reply, serve};
        let (base, _rx) = serve(1, |_| Reply::ok("https://i.example/s"));
        let host = captare_upload::sxcu::parse(&format!(r#"{{"Version":"15.0.0","Name":"Mock","DestinationType":"FileUploader","RequestURL":"{base}/up","Body":"Binary"}}"#)).unwrap();
        let mut config = Config::default();
        config.upload.allow_insecure_http = true;
        config.upload.timeout_secs = 10;
        let task = TaskSettings { file_destination: "custom:Mock".into(), ..TaskSettings::default() };
        let env = Env { config, task, secrets: Secrets::default(), registry: Registry::new(vec![host]), history: std::sync::Mutex::new(History::open_in_memory().unwrap()) };
        let dir = tempfile::tempdir().unwrap();
        let tmp = dir.path().join("stdin.bin");
        std::fs::write(&tmp, [1u8, 2, 3]).unwrap();
        let files = vec![("-".to_string(), Prepared { path: tmp.clone(), original: tmp }, false)];
        let res = upload_files(&env, &files, &UploadOptions::default(), &|_, _| {}, Out { json: true, quiet: true });
        assert_eq!(res[0].error, None);
        let entries = env.history.lock().unwrap().query(&Default::default()).unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!((entries[0].file_name.as_str(), entries[0].file_path.as_deref()), ("stdin.bin", None));
    }

    /// "Retry Failed Uploads" counts here too, and all tries use one (random) name: a file
    /// that was stored although its answer got lost is replaced, not stored twice.
    #[test]
    fn retries_keep_the_name() {
        use captare_upload::mock::{Reply, serve};
        let tries = std::sync::atomic::AtomicUsize::new(0);
        let (base, rx) = serve(2, move |_| Reply { status: if tries.fetch_add(1, Ordering::SeqCst) == 0 { 500 } else { 201 }, headers: vec![], body: String::new() });
        let mut config = Config::default();
        config.upload.timeout_secs = 10;
        assert!(config.upload.random_file_name && config.upload.retries == 1, "the defaults");
        let options = toml::Table::from_iter([("url", base.as_str()), ("username", "bob"), ("path", "")].map(|(k, v)| (k.to_string(), v.into())));
        config.uploaders.insert("webdav".into(), options);
        let mut secrets = Secrets::default();
        secrets.set("webdav.password", "pw-test");
        let task = TaskSettings { file_destination: "webdav".into(), ..TaskSettings::default() };
        let env = Env { config, task, secrets, registry: Registry::new(vec![]), history: std::sync::Mutex::new(History::open_in_memory().unwrap()) };
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("x.bin");
        std::fs::write(&bin, [1u8, 2, 3]).unwrap();
        let files = vec![("x.bin".to_string(), Prepared { path: bin.clone(), original: bin }, false)];
        let res = upload_files(&env, &files, &UploadOptions::default(), &|_, _| {}, Out { json: true, quiet: true });
        assert_eq!(res[0].error, None);
        let paths: Vec<String> = rx.try_iter().map(|r| r.path).collect();
        assert_eq!(paths.len(), 2);
        assert_eq!(paths[0], paths[1]);
        assert_ne!(paths[0], "/x.bin");
        assert!(res[0].url.as_deref().is_some_and(|u| u.ends_with(&paths[0])));
    }

    /// Standard input named with --name keeps that name, although "Random File Names" is on.
    #[test]
    fn a_typed_name_is_not_replaced() {
        use captare_upload::mock::{Reply, serve};
        let (base, rx) = serve(6, |_| Reply { status: 201, headers: vec![], body: String::new() });
        let mut config = Config::default();
        config.upload.timeout_secs = 10;
        assert!(config.upload.random_file_name, "the default");
        let options = toml::Table::from_iter([("url", base.as_str()), ("username", "bob"), ("path", "")].map(|(k, v)| (k.to_string(), v.into())));
        config.uploaders.insert("webdav".into(), options);
        let mut secrets = Secrets::default();
        secrets.set("webdav.password", "pw-test");
        let task = TaskSettings { file_destination: "webdav".into(), text_destination: "webdav".into(), ..TaskSettings::default() };
        let env = Env { config, task, secrets, registry: Registry::new(vec![]), history: std::sync::Mutex::new(History::open_in_memory().unwrap()) };
        let dir = tempfile::tempdir().unwrap();
        let named = dir.path().join("report.bin");
        std::fs::write(&named, [1u8, 2, 3]).unwrap();
        let files = vec![("-".to_string(), Prepared { path: named.clone(), original: named }, false)];
        let opts = UploadOptions { stdin_named: true, ..UploadOptions::default() };
        let res = upload_files(&env, &files, &opts, &|_, _| {}, Out { json: true, quiet: true });
        assert_eq!(res[0].error, None);
        // Text from standard input too, instead of a time stamp.
        let note = dir.path().join("notes.txt");
        std::fs::write(&note, "hello").unwrap();
        let files = vec![("-".to_string(), Prepared { path: note.clone(), original: note }, false)];
        let opts = UploadOptions { stdin_named: true, text: true, ..UploadOptions::default() };
        let res = upload_files(&env, &files, &opts, &|_, _| {}, Out { json: true, quiet: true });
        assert_eq!(res[0].error, None);
        // Before each upload the names there are looked at, after it how much of it is stored.
        let paths: Vec<String> = rx.try_iter().filter(|r| r.method == "PUT").map(|r| r.path).collect();
        assert_eq!(paths, ["/report.bin", "/notes.txt"]);
    }

    /// The percentage on the command line is cleared when an upload fails or tries again.
    #[test]
    fn progress_line_is_cleared() {
        let clear = Some("\r    \r".to_string());
        assert_eq!(progress_step(u64::MAX, 0, 0), (u64::MAX, None));
        assert_eq!(progress_step(u64::MAX, 42, 100), (42, Some("\r 42%".into())));
        assert_eq!(progress_step(42, 42, 100), (42, None));
        // A failed try, or the end of a file: the 42% goes.
        assert_eq!(progress_step(42, 0, 0), (u64::MAX, clear.clone()));
        assert_eq!(progress_step(99, 100, 100), (u64::MAX, clear));
        assert_eq!(progress_step(u64::MAX, 0, 100), (0, Some("\r  0%".into())));
    }

    /// Shortening several links reports each: one failure doesn't lose the others.
    #[test]
    fn shortening_reports_each_link() {
        let urls = vec!["https://a.example/1".to_string(), "https://b.example/2".to_string()];
        let results = vec![Err(anyhow!("server on fire")), Ok(captare_upload::ShortLink { url: "https://s.example/b".to_string(), ..Default::default() })];
        let v = shorten_json(&urls, &results, "is_gd");
        assert_eq!(v[0], serde_json::json!({ "url": "https://a.example/1", "destination": "is_gd", "error": "server on fire" }));
        assert_eq!(v[1], serde_json::json!({ "url": "https://b.example/2", "destination": "is_gd", "short_url": "https://s.example/b" }));
    }
}
