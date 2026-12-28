//! Remote storage browser (ShareX "Remote storage browser"): list, delete and download
//! files on a configured destination, reusing each uploader's options and secrets.
//!
//! Paths are `/`-separated and relative to the destination's root (`""` = root). For
//! Google Drive a path is a file/folder ID instead. All functions are blocking.
//!
//! Secrets changed while browsing (refreshed OAuth tokens, a newly pinned SFTP host key)
//! are queued, as are tokens refreshed by an upload that then failed; the app must persist
//! them via [`take_updated_secrets`].

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use anyhow::{anyhow, bail, Context, Result};
use base64::Engine;
use chrono::{DateTime, TimeZone, Utc};
use ureq::http::Method;

use crate::builtin::{base, json_str, need};
use crate::http::{copy_capped, pct, snippet, Request};
use crate::sigv4::{self, Credentials};
use crate::{oauth, Registry, UploadContext};

mod azure;
mod b2;
mod dropbox;
mod folders;
mod ftp;
mod gcs;
mod gdrive;
mod local;
mod onedrive;
mod s3;
mod taken;
mod webdav;
mod xml;

/// Reads a listing, for the fuzz tests.
#[cfg(feature = "fuzzing")]
pub fn xml_listing(text: &str) {
    if let Ok(x) = xml::Xml::parse(text) {
        let root = x.root();
        let _ = (root.text_of("Name"), root.all("Contents").count());
    }
}

use azure::*;
use b2::*;
use dropbox::*;
use gcs::*;
use gdrive::*;
use local::*;
use onedrive::*;
use s3::*;
pub use folders::{folder_key, folder_setting, has_folders, new_folder, rename};
pub use taken::{There, names_there};
use webdav::*;
pub(crate) use webdav::webdav_size;
use xml::*;

/// The largest file a download to `dest` may be: what its disk has room for.
fn max_download(dest: &Path) -> u64 {
    room(dest.parent().and_then(captare_core::fsutil::free_space))
}

/// How much of `free` bytes a download may fill: the system keeps a twentieth, at most
/// 512 MB. Unknown free space is no limit.
fn room(free: Option<u64>) -> u64 {
    free.map(|f| f - (f / 20).min(512 << 20)).unwrap_or(u64::MAX - 1)
}

#[derive(Debug, Clone, PartialEq)]
pub struct RemoteEntry {
    pub name: String,
    pub path: String,
    pub is_dir: bool,
    pub size: Option<u64>,
    pub modified: Option<DateTime<Utc>>,
    pub public_url: Option<String>,
}

const BROWSABLE: &[&str] =
    &["s3", "ftp", "webdav", "shared_folder", "localhost", "gcs", "azure", "b2", "dropbox", "google_drive", "onedrive"];

/// Whether the destination `id` can be browsed (extra accounts of a browsable service too).
pub fn supports_browse(id: &str) -> bool {
    BROWSABLE.contains(&id) || account_base(id).is_some()
}

/// The browsable service an extra account (`ftp@Work`) belongs to.
fn account_base(id: &str) -> Option<&str> {
    crate::accounts::split(id).map(|(b, _)| b).filter(|b| BROWSABLE.contains(b))
}

/// Run `f` for the base service with the account's secrets; secrets it changes are
/// remembered under the account's keys.
pub(crate) fn via_account<R>(acct: &str, base: &str, ctx: &UploadContext, f: impl FnOnce(&UploadContext) -> Result<R>) -> Result<R> {
    let secrets = crate::accounts::view(ctx.secrets, base, acct);
    let inner = UploadContext { secrets: &secrets, ..*ctx };
    let before = ACCOUNT.replace(Some((base.to_string(), acct.to_string())));
    let r = f(&inner);
    ACCOUNT.set(before);
    r
}

thread_local! {
    /// The (service, account) this thread works for in [`via_account`].
    static ACCOUNT: std::cell::RefCell<Option<(String, String)>> = const { std::cell::RefCell::new(None) };
}

static UPDATED: Mutex<Vec<(String, String)>> = Mutex::new(Vec::new());

/// Held by tests that take the changed secrets, which are shared by all threads.
#[cfg(test)]
pub(crate) static TAKES_UPDATED: Mutex<()> = Mutex::new(());

fn remember(v: Vec<(String, String)>) {
    if v.is_empty() {
        return;
    }
    // Under the right keys from the start: other threads take them at any time.
    let v = ACCOUNT.with_borrow(|a| match a {
        Some((base, acct)) => crate::accounts::unmap(v, base, acct),
        None => v,
    });
    log::debug!("changed values to save: {}", v.iter().map(|(k, _)| k.as_str()).collect::<Vec<_>>().join(", "));
    if let Ok(mut u) = UPDATED.lock() {
        u.extend(v);
    }
}

/// A listing goes on after page `n`; after the hundredth it does not.
fn next_page(service: &str, n: u32, entries: usize) {
    if n == 100 {
        log::warn!("{service}: the folder is too large, the listing stops after {n} pages ({entries} entries)");
    } else {
        log::debug!("{service}: {entries} entries after page {n}, getting the next one");
    }
}

/// `path` for the log; Google Drive's are ids that may open the file.
fn shown<'a>(id: &str, path: &'a str) -> &'a str {
    match path {
        "" => "the top folder",
        _ if account_base(id).unwrap_or(id) == "google_drive" => "an item by its id",
        p => p,
    }
}

/// Log how `f` went; the caller reports the error itself.
fn logged<R>(id: &str, what: &str, path: &str, done: impl FnOnce(&R) -> (log::Level, String), f: impl FnOnce() -> Result<R>) -> Result<R> {
    let start = std::time::Instant::now();
    let path = shown(id, path);
    log::debug!("{id}: {what} {path}");
    let r = f();
    let ms = start.elapsed().as_millis();
    match &r {
        Ok(v) => {
            let (level, text) = done(v);
            log::log!(level, "{id}: {what} {path} done in {ms} ms{text}");
        }
        Err(_) => log::debug!("{id}: {what} {path} failed after {ms} ms"),
    }
    r
}

/// Add changed secrets to those [`take_updated_secrets`] returns.
pub fn queue_updated_secrets(v: Vec<(String, String)>) {
    remember(v);
}

/// Secret values changed by browse operations, and tokens renewed by uploads, also by those that
/// still run or failed (full `"<id>.<field>"` keys); save them.
pub fn take_updated_secrets() -> Vec<(String, String)> {
    UPDATED.lock().map(|mut u| std::mem::take(&mut *u)).unwrap_or_default()
}

/// Uploader options that make an upload land in `dir` of the browser (for destinations
/// with a target folder option). `None` = upload normally.
pub fn upload_options(id: &str, options: &toml::Table, dir: &str) -> Option<toml::Table> {
    let mut o = options.clone();
    let (key, value) = match account_base(id).unwrap_or(id) {
        "s3" | "webdav" | "shared_folder" | "localhost" | "gcs" | "azure" | "b2" | "onedrive" => ("path", dir.to_string()),
        "dropbox" => ("path", format!("/{dir}")),
        // The browser shows the server from `/` when the sub-folder is absolute.
        "ftp" if crate::builtin::ftp::is_absolute(options) => ("subfolder", format!("/{dir}")),
        "ftp" => ("subfolder", dir.to_string()),
        "google_drive" if !dir.is_empty() => ("folder_id", dir.to_string()),
        "google_drive" => return Some(o),
        _ => return None,
    };
    // FTP replaces this one before it reads the template, and knows no way to write it.
    if key == "subfolder" && value.contains("%host") {
        log::debug!("{id}: the folder has %host in its name, uploading to the configured folder instead");
        return None;
    }
    // The uploaders read the folder as a template, where `%%` is a plain `%`.
    let value = if key == "folder_id" { value } else { value.replace('%', "%%") };
    o.insert(key.into(), toml::Value::String(value));
    Some(o)
}

/// Parent of a path (`"a/b/c"` → `"a/b"`, `"a"` → `""`).
pub fn parent(path: &str) -> String {
    path.trim_matches('/').rsplit_once('/').map(|(p, _)| p.to_string()).unwrap_or_default()
}

/// Validated path segments: no `..`, no control characters, no backslashes.
fn segments(path: &str) -> Result<Vec<String>> {
    let mut out = Vec::new();
    for s in path.split('/') {
        if s.is_empty() || s == "." {
            continue;
        }
        if s == ".." || s.chars().any(|c| c.is_control() || c == '\\') {
            bail!("invalid path {path:?}");
        }
        out.push(s.to_string());
    }
    Ok(out)
}

/// Unicode bidi/format controls that make a name display differently from what it is.
fn is_bidi_control(c: char) -> bool {
    matches!(c, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

/// Server listings are untrusted: drop entries whose name does not match a single path
/// segment (so the row shown is the file acted on), neutralise control/bidi characters
/// in displayed names, and keep only web links as public URLs.
fn sanitize_listing(id: &str, v: &mut Vec<RemoteEntry>) {
    let all = v.len();
    v.retain(|e| {
        let bad_name = e.name.is_empty() || e.name == "." || e.name == ".." || e.name.contains(['/', '\\']);
        // Google Drive paths are opaque IDs and its names may contain slashes.
        id == "google_drive" || (!bad_name && clean(&e.path).is_ok())
    });
    if v.len() < all {
        log::debug!("{id}: {} entries left out, their names are not usable", all - v.len());
    }
    for e in v.iter_mut() {
        if e.name.chars().any(|c| c.is_control() || is_bidi_control(c) || c == '/' || c == '\\') {
            e.name = e.name.chars().map(|c| if c.is_control() || is_bidi_control(c) || c == '/' || c == '\\' { '_' } else { c }).collect();
        }
        if let Some(u) = &e.public_url {
            let web = url::Url::parse(u).map(|p| matches!(p.scheme(), "http" | "https")).unwrap_or(false);
            if !web || u.chars().any(char::is_control) {
                e.public_url = None;
            }
        }
    }
}

fn clean(path: &str) -> Result<String> {
    Ok(segments(path)?.join("/"))
}

fn join(dir: &str, name: &str) -> String {
    if dir.is_empty() { name.to_string() } else { format!("{dir}/{name}") }
}

fn file_name_of(path: &str) -> String {
    path.trim_end_matches('/').rsplit('/').next().unwrap_or(path).to_string()
}

fn encode_path(path: &str) -> String {
    path.split('/').map(pct).collect::<Vec<_>>().join("/")
}

fn check(registry: &Registry, id: &str, ctx: &UploadContext) -> Result<()> {
    let up = registry.get(id).ok_or_else(|| anyhow!("unknown destination {id:?}"))?;
    if !supports_browse(id) {
        bail!("\"{}\" does not support browsing", up.name());
    }
    if !up.is_configured(ctx.options, ctx.secrets) {
        bail!("\"{}\" is not configured - open its settings first", up.name());
    }
    Ok(())
}

/// List the folder `dir` (folders first, then by name).
pub fn list(registry: &Registry, id: &str, ctx: &UploadContext, dir: &str) -> Result<Vec<RemoteEntry>> {
    let count = |v: &Vec<RemoteEntry>| {
        let dirs = v.iter().filter(|e| e.is_dir).count();
        (log::Level::Debug, format!(", {dirs} folders and {} files", v.len() - dirs))
    };
    logged(id, "listing", dir, count, || list_inner(registry, id, ctx, dir))
}

fn list_inner(registry: &Registry, id: &str, ctx: &UploadContext, dir: &str) -> Result<Vec<RemoteEntry>> {
    list_from(registry, id, ctx, dir, "")
}

/// [`list_inner`], where the service can: only what begins with `start`.
fn list_from(registry: &Registry, id: &str, ctx: &UploadContext, dir: &str, start: &str) -> Result<Vec<RemoteEntry>> {
    if let Some(base) = account_base(id) {
        return via_account(id, base, ctx, |c| list_from(registry, base, c, dir, start));
    }
    check(registry, id, ctx)?;
    let dir = if id == "google_drive" { dir.trim().to_string() } else { clean(dir)? };
    let mut v = match id {
        "s3" => S3::from_ctx(ctx)?.list(ctx, &dir, start)?,
        "webdav" => webdav_list(ctx, &dir)?,
        "shared_folder" | "localhost" => local_list(ctx, &dir)?,
        "ftp" => ftp::list(ctx, &dir)?,
        "gcs" => gcs_list(ctx, &dir, start)?,
        "azure" => Azure::from_ctx(ctx)?.list(ctx, &dir, start)?,
        "b2" => B2::authorize(ctx)?.list(ctx, &dir, start)?,
        "dropbox" => dropbox_list(ctx, &dir)?,
        "google_drive" => gdrive_list(ctx, &dir)?,
        "onedrive" => onedrive_list(ctx, &dir)?,
        _ => bail!("browsing is not supported for {id:?}"),
    };
    sanitize_listing(id, &mut v);
    v.sort_by(|a, b| b.is_dir.cmp(&a.is_dir).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())));
    Ok(v)
}

/// Delete the file at `path` (folders are refused).
pub fn delete(registry: &Registry, id: &str, ctx: &UploadContext, path: &str) -> Result<()> {
    logged(id, "deleting", path, |_| (log::Level::Info, String::new()), || delete_inner(registry, id, ctx, path))
}

fn delete_inner(registry: &Registry, id: &str, ctx: &UploadContext, path: &str) -> Result<()> {
    if let Some(base) = account_base(id) {
        return via_account(id, base, ctx, |c| delete_inner(registry, base, c, path));
    }
    check(registry, id, ctx)?;
    let path = if id == "google_drive" { gdrive_id(path)? } else { clean(path)? };
    if path.is_empty() {
        bail!("nothing to delete");
    }
    match id {
        "s3" => S3::from_ctx(ctx)?.delete(ctx, &path),
        "webdav" => webdav_delete(ctx, &path),
        "shared_folder" | "localhost" => local_delete(ctx, &path),
        "ftp" => ftp::delete(ctx, &path),
        "gcs" => gcs_delete(ctx, &path),
        "azure" => Azure::from_ctx(ctx)?.delete(ctx, &path),
        "b2" => B2::authorize(ctx)?.delete(ctx, &path),
        "dropbox" => dropbox_delete(ctx, &path),
        "google_drive" => gdrive_delete(ctx, &path),
        "onedrive" => onedrive_delete(ctx, &path),
        _ => bail!("browsing is not supported for {id:?}"),
    }
}

/// Download the file at `path` into `dest` (streamed, as large as the disk has room for).
pub fn download(registry: &Registry, id: &str, ctx: &UploadContext, path: &str, dest: &Path) -> Result<()> {
    let saved = |_: &()| {
        let size = std::fs::metadata(dest).map_or("unknown size".to_string(), |m| format!("{} bytes", m.len()));
        (log::Level::Info, format!(", {size} in {}", dest.display()))
    };
    logged(id, "downloading", path, saved, || {
        let mut tries = 0;
        loop {
            match download_inner(registry, id, ctx, path, dest) {
                // Over HTTP a broken download goes on by itself; FTP and SFTP begin again.
                Err(e) if account_base(id).unwrap_or(id) == "ftp" && tries < ctx.settings.retries.min(5) && crate::is_retryable(&e) => {
                    ctx.check_cancel()?;
                    tries += 1;
                    log::warn!("{id}: the download failed, trying again ({tries}/{}): {e:#}", ctx.settings.retries);
                    crate::transfer::pause(tries, ctx.cancel)?;
                }
                r => return r,
            }
        }
    })
}

fn download_inner(registry: &Registry, id: &str, ctx: &UploadContext, path: &str, dest: &Path) -> Result<()> {
    if let Some(base) = account_base(id) {
        return via_account(id, base, ctx, |c| download_inner(registry, base, c, path, dest));
    }
    check(registry, id, ctx)?;
    let path = if id == "google_drive" { gdrive_id(path)? } else { clean(path)? };
    if path.is_empty() {
        bail!("nothing to download");
    }
    match id {
        "s3" => S3::from_ctx(ctx)?.download(ctx, &path, dest),
        "webdav" => webdav_download(ctx, &path, dest),
        "shared_folder" | "localhost" => local_download(ctx, &path, dest),
        "ftp" => ftp::download(ctx, &path, dest),
        "gcs" => gcs_download(ctx, &path, dest),
        "azure" => Azure::from_ctx(ctx)?.download(ctx, &path, dest),
        "b2" => B2::authorize(ctx)?.download(ctx, &path, dest),
        "dropbox" => dropbox_download(ctx, &path, dest),
        "google_drive" => gdrive_download(ctx, &path, dest),
        "onedrive" => onedrive_download(ctx, &path, dest),
        _ => bail!("browsing is not supported for {id:?}"),
    }
}

fn http_download(ctx: &UploadContext, req: Request, dest: &Path) -> Result<()> {
    ctx.http()?.download(req, &ctx.monitor(), dest, max_download(dest))?;
    Ok(())
}

fn parse_rfc3339(s: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(s.trim()).ok().map(|d| d.with_timezone(&Utc))
}

fn parse_rfc2822(s: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc2822(s.trim()).ok().map(|d| d.with_timezone(&Utc))
}

fn from_system(t: std::time::SystemTime) -> Option<DateTime<Utc>> {
    let d = t.duration_since(std::time::UNIX_EPOCH).ok()?;
    Utc.timestamp_opt(d.as_secs() as i64, d.subsec_nanos()).single()
}

fn num(v: &serde_json::Value) -> Option<u64> {
    v.as_u64().or_else(|| v.as_str().and_then(|s| s.parse().ok()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mock::{serve, Env, Reply};

    fn reg() -> Registry {
        Registry::new(vec![])
    }

    #[test]
    fn paths() {
        assert_eq!(parent("a/b/c"), "a/b");
        assert_eq!(parent("a"), "");
        assert_eq!(clean("/a//./b/").unwrap(), "a/b");
        assert!(clean("a/../b").is_err());
        assert!(clean("a\\b").is_err());
        assert!(supports_browse("s3") && !supports_browse("imgur"));
        assert_eq!(percent_decode("a%20b%C3%A9%zz%é"), "a béé%zz%é".replacen("éé", "é", 1));
        let o = upload_options("ftp", &toml::Table::new(), "x/y").unwrap();
        assert_eq!(o["subfolder"].as_str(), Some("x/y"));
        for (dir, want) in [("x/y", "/x/y"), ("", "/")] {
            assert_eq!(upload_options("ftp@Two", &toml::Table::from_iter([("subfolder".to_string(), "/srv/%y".into())]), dir).unwrap()["subfolder"].as_str(), Some(want));
        }
        assert_eq!(upload_options("dropbox", &toml::Table::new(), "a").unwrap()["path"].as_str(), Some("/a"));
        assert!(upload_options("imgur", &toml::Table::new(), "a").is_none());
        // A `%` in a folder's name is not a name token.
        for (id, key) in [("s3", "path"), ("webdav", "path"), ("dropbox", "path"), ("ftp", "subfolder")] {
            let o = upload_options(id, &toml::Table::new(), "a/100% %y done").unwrap();
            let dir = captare_core::naming::expand(o[key].as_str().unwrap(), &Default::default());
            assert_eq!(dir.trim_start_matches('/'), "a/100% %y done", "{id}");
        }
        assert!(upload_options("ftp", &toml::Table::new(), "%host").is_none(), "FTP fills in %host first");
    }

    /// Other threads take the changed secrets at any time: an account's must never be
    /// there under the main account's keys, nor the other way round.
    #[test]
    fn secrets_changed_for_an_account_stay_its_own() {
        let _alone = TAKES_UPDATED.lock().unwrap_or_else(|e| e.into_inner());
        let env = Env::new();
        let mut during = Vec::new();
        via_account("dropbox@Work", "dropbox", &env.ctx(), |_| {
            remember(vec![("dropbox.account_test".into(), "work".into())]);
            std::thread::scope(|s| {
                s.spawn(|| during = take_updated_secrets());
            });
            std::thread::scope(|s| {
                s.spawn(|| remember(vec![("dropbox.account_test".into(), "main".into())]));
            });
            Ok(())
        })
        .unwrap();
        during.extend(take_updated_secrets());
        during.retain(|(k, _)| k.ends_with(".account_test"));
        assert_eq!(during, [("dropbox@Work.account_test".to_string(), "work".to_string()), ("dropbox.account_test".into(), "main".into())]);
    }

    #[test]
    fn hostile_listing_is_sanitized() {
        let e = |name: &str, path: &str, url: Option<&str>| RemoteEntry {
            name: name.into(),
            path: path.into(),
            is_dir: false,
            size: None,
            modified: None,
            public_url: url.map(str::to_string),
        };
        let mut v = vec![
            e("a/b", "d/a/b", None),
            e("..", "d/..", None),
            e("ok\u{202e}gnp.exe", "d/ok\u{202e}gnp.exe", Some("file:///etc/passwd")),
            e("fine.png", "d/fine.png", Some("https://x.example/fine.png")),
        ];
        sanitize_listing("ftp", &mut v);
        assert_eq!(v.len(), 2);
        assert_eq!(v[0].name, "ok_gnp.exe");
        assert_eq!(v[0].public_url, None);
        assert_eq!(v[1].public_url.as_deref(), Some("https://x.example/fine.png"));
        let mut g = vec![e("a/b", "1AbC", Some("javascript:alert(1)"))];
        sanitize_listing("google_drive", &mut g);
        assert_eq!((g[0].name.as_str(), g[0].public_url.is_none()), ("a_b", true));
    }

    #[test]
    fn xml_empty_elements_are_capped() {
        let big = format!("<r>{}</r>", "<a/>".repeat(200_001));
        assert!(Xml::parse(&big).is_err());
    }

    #[test]
    fn xml_entities_and_namespaces() {
        let x = Xml::parse(r#"<?xml version="1.0"?><d:a xmlns:d="DAV:"><d:b>x &amp; y</d:b><c/></d:a>"#).unwrap();
        assert_eq!(x.root().name, "a");
        assert_eq!(x.root().text_of("b"), Some("x & y"));
        assert!(x.root().child("c").is_some());
    }

    fn s3_env(base: &str) -> Env {
        let mut env = Env::new();
        for (k, v) in [("endpoint", base), ("bucket", "shots"), ("path_style", "true"), ("public_url", "https://cdn.example.com")] {
            env.options.insert(k.into(), v.into());
        }
        env.secrets.set("s3.access_key", "AK");
        env.secrets.set("s3.secret_key", "SK");
        env
    }

    #[test]
    fn s3_list_delete_download() {
        let listing = r#"<?xml version="1.0" encoding="UTF-8"?>
<ListBucketResult xmlns="http://s3.amazonaws.com/doc/2006-03-01/">
  <Name>shots</Name><Prefix>2026/</Prefix><IsTruncated>false</IsTruncated>
  <Contents><Key>2026/a b.png</Key><LastModified>2026-11-01T10:00:00.000Z</LastModified><Size>1234</Size></Contents>
  <Contents><Key>2026/</Key><Size>0</Size></Contents>
  <CommonPrefixes><Prefix>2026/11/</Prefix></CommonPrefixes>
</ListBucketResult>"#;
        let (base, rx) = serve(3, move |r| match r.method.as_str() {
            "GET" if r.path.contains("list-type=2") => Reply::ok(listing),
            "DELETE" => Reply { status: 204, headers: vec![], body: String::new() },
            _ => Reply::ok("PNGDATA"),
        });
        let env = s3_env(&base);
        let r = reg();
        let v = list(&r, "s3", &env.ctx(), "2026").unwrap();
        assert_eq!(v.len(), 2);
        assert!(v[0].is_dir && v[0].path == "2026/11" && v[0].name == "11");
        assert_eq!(v[1].name, "a b.png");
        assert_eq!(v[1].size, Some(1234));
        assert_eq!(v[1].public_url.as_deref(), Some("https://cdn.example.com/2026/a%20b.png"));
        assert!(v[1].modified.is_some());
        let req = rx.recv().unwrap();
        assert!(req.path.starts_with("/shots?"), "{}", req.path);
        assert!(req.path.contains("prefix=2026%2F") && req.path.contains("delimiter=%2F"));
        assert!(req.header("authorization").unwrap().starts_with("AWS4-HMAC-SHA256 Credential=AK/"));

        delete(&r, "s3", &env.ctx(), "2026/a b.png").unwrap();
        let req = rx.recv().unwrap();
        assert_eq!(req.method, "DELETE");
        assert_eq!(req.path, "/shots/2026/a%20b.png");

        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("out.png");
        download(&r, "s3", &env.ctx(), "2026/a b.png", &dest).unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), b"PNGDATA");
        assert_eq!(rx.recv().unwrap().method, "GET");
    }

    #[test]
    fn s3_error_is_reported() {
        let (base, _rx) = serve(1, |_| Reply { status: 403, headers: vec![], body: "<Error><Message>Access Denied</Message></Error>".into() });
        let env = s3_env(&base);
        let e = list(&reg(), "s3", &env.ctx(), "").unwrap_err();
        assert!(format!("{e:#}").contains("Access Denied"));
    }

    #[test]
    fn webdav_propfind() {
        let body = r#"<?xml version="1.0"?>
<d:multistatus xmlns:d="DAV:">
 <d:response><d:href>/dav/files/bob/Shots/</d:href><d:propstat><d:prop><d:resourcetype><d:collection/></d:resourcetype></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>
 <d:response><d:href>/dav/files/bob/Shots/sub/</d:href><d:propstat><d:prop><d:resourcetype><d:collection/></d:resourcetype><d:getlastmodified>Mon, 02 Nov 2026 10:00:00 GMT</d:getlastmodified></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>
 <d:response><d:href>/dav/files/bob/Shots/my%20shot.png</d:href><d:propstat><d:prop><d:resourcetype/><d:getcontentlength>42</d:getcontentlength><d:getlastmodified>Mon, 02 Nov 2026 10:00:00 GMT</d:getlastmodified></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>
</d:multistatus>"#;
        let (base, rx) = serve(1, move |_| Reply { status: 207, headers: vec![], body: body.into() });
        let mut env = Env::new();
        env.options.insert("url".into(), format!("{base}/dav/files/bob").into());
        env.options.insert("username".into(), "bob".into());
        env.secrets.set("webdav.password", "pw");
        let v = list(&reg(), "webdav", &env.ctx(), "Shots").unwrap();
        assert_eq!(v.len(), 2);
        assert!(v[0].is_dir && v[0].path == "Shots/sub");
        assert_eq!(v[1].path, "Shots/my shot.png");
        assert_eq!(v[1].size, Some(42));
        assert_eq!(v[1].public_url.as_deref(), Some(format!("{base}/dav/files/bob/Shots/my%20shot.png").as_str()));
        let req = rx.recv().unwrap();
        assert_eq!(req.method, "PROPFIND");
        assert_eq!(req.path, "/dav/files/bob/Shots/");
        assert_eq!(req.header("depth"), Some("1"));
        assert!(req.header("authorization").unwrap().starts_with("Basic "));
    }

    #[test]
    fn webdav_refuses_deleting_folders() {
        let body = r#"<d:multistatus xmlns:d="DAV:"><d:response><d:href>/x/</d:href><d:propstat><d:prop><d:resourcetype><d:collection/></d:resourcetype></d:prop></d:propstat></d:response></d:multistatus>"#;
        let (base, _rx) = serve(1, move |_| Reply { status: 207, headers: vec![], body: body.into() });
        let mut env = Env::new();
        env.options.insert("url".into(), base.into());
        env.options.insert("username".into(), "bob".into());
        env.secrets.set("webdav.password", "pw");
        assert!(delete(&reg(), "webdav", &env.ctx(), "x").is_err());
    }

    #[test]
    fn local_folder_is_confined() {
        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        std::fs::create_dir(root.path().join("sub")).unwrap();
        std::fs::write(root.path().join("a.png"), b"AAAA").unwrap();
        std::fs::write(root.path().join("sub/b.txt"), b"B").unwrap();
        std::fs::write(outside.path().join("secret.txt"), b"S").unwrap();
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(outside.path(), root.path().join("escape")).unwrap();
            std::os::unix::fs::symlink(outside.path().join("secret.txt"), root.path().join("link.txt")).unwrap();
        }
        let mut env = Env::new();
        env.options.insert("directory".into(), root.path().to_string_lossy().into_owned().into());
        env.options.insert("url_base".into(), "https://i.example/".into());
        let r = reg();
        let v = list(&r, "shared_folder", &env.ctx(), "").unwrap();
        let names: Vec<&str> = v.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, vec!["sub", "a.png"]);
        assert_eq!(v[1].size, Some(4));
        assert_eq!(v[1].public_url.as_deref(), Some("https://i.example/a.png"));
        let sub = list(&r, "shared_folder", &env.ctx(), "sub").unwrap();
        assert_eq!(sub[0].path, "sub/b.txt");
        // An extra account browses its own folder (the options passed are the account's).
        let mut ra = reg();
        ra.add_accounts(["shared_folder@Two"]);
        assert!(supports_browse("shared_folder@Two") && !supports_browse("imgur@Two"));
        let via = list(&ra, "shared_folder@Two", &env.ctx(), "sub").unwrap();
        assert_eq!(via[0].path, "sub/b.txt");
        assert_eq!(upload_options("ftp@Two", &toml::Table::new(), "x").unwrap()["subfolder"].as_str(), Some("x"));

        assert!(list(&r, "shared_folder", &env.ctx(), "..").is_err());
        assert!(list(&r, "shared_folder", &env.ctx(), "escape").is_err());
        let dest_dir = tempfile::tempdir().unwrap();
        assert!(download(&r, "shared_folder", &env.ctx(), "link.txt", &dest_dir.path().join("x")).is_err());
        assert!(download(&r, "shared_folder", &env.ctx(), "../secret.txt", &dest_dir.path().join("x")).is_err());
        assert!(delete(&r, "shared_folder", &env.ctx(), "escape/secret.txt").is_err());
        assert!(outside.path().join("secret.txt").exists());

        let dest = dest_dir.path().join("a.png");
        download(&r, "shared_folder", &env.ctx(), "a.png", &dest).unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), b"AAAA");
        assert!(delete(&r, "shared_folder", &env.ctx(), "sub").is_err());
        delete(&r, "shared_folder", &env.ctx(), "a.png").unwrap();
        assert!(!root.path().join("a.png").exists());
        // Unconfigured destinations are refused.
        assert!(list(&r, "localhost", &Env::new().ctx(), "").is_err());
    }

    #[test]
    fn dropbox_listing_with_cursor() {
        let (base, rx) = serve(2, |r| {
            if r.path.ends_with("/continue") {
                Reply::ok(r#"{"entries":[{".tag":"folder","name":"Old","path_display":"/Captare/Old"}],"has_more":false}"#)
            } else {
                Reply::ok(r#"{"entries":[{".tag":"file","name":"x.png","path_display":"/Captare/x.png","size":5,"server_modified":"2026-11-02T10:00:00Z"}],"has_more":true,"cursor":"C1"}"#)
            }
        });
        let mut env = Env::new();
        env.options.insert("api_base".into(), base.into());
        env.secrets.set("dropbox.client_id", "cid");
        env.secrets.set("dropbox.access_token", "TOKEN");
        let v = list(&reg(), "dropbox", &env.ctx(), "Captare").unwrap();
        assert_eq!(v.len(), 2);
        assert!(v[0].is_dir && v[0].path == "Captare/Old");
        assert_eq!(v[1].size, Some(5));
        let first = rx.recv().unwrap();
        assert!(String::from_utf8_lossy(&first.body).contains("\"/Captare\""));
        assert_eq!(first.header("authorization"), Some("Bearer TOKEN"));
        assert!(String::from_utf8_lossy(&rx.recv().unwrap().body).contains("C1"));
    }

    #[test]
    fn gcs_listing() {
        let (base, rx) = serve(1, |_| {
            Reply::ok(r#"{"prefixes":["2026/11/"],"items":[{"name":"2026/a.png","size":"7","updated":"2026-11-02T10:00:00.000Z"}]}"#)
        });
        let mut env = Env::new();
        env.options.insert("api_base".into(), base.into());
        env.options.insert("bucket".into(), "bk".into());
        env.secrets.set("gcs.client_id", "cid");
        env.secrets.set("gcs.access_token", "TOKEN");
        let v = list(&reg(), "gcs", &env.ctx(), "2026").unwrap();
        assert_eq!(v[0].path, "2026/11");
        assert_eq!(v[1].size, Some(7));
        assert_eq!(v[1].public_url.as_deref(), Some("https://storage.googleapis.com/bk/2026/a.png"));
        assert!(rx.recv().unwrap().path.contains("prefix=2026%2F"));
    }

    #[test]
    fn downloads_are_limited_by_the_disk_only() {
        // An archive over 2 GB fits on a disk with 10 GB free, not on one with 2.
        assert!(room(Some(10 << 30)) > 9 << 30);
        assert!(room(Some(2 << 30)) < 2 << 30);
        assert_eq!(room(Some(0)), 0);
        assert!(room(None) > 1 << 60);
    }

    #[test]
    fn download_is_capped_and_atomic() {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("f.bin");
        static NOOP: fn(u64, u64) = |_, _| {};
        let cancel = std::sync::atomic::AtomicBool::new(false);
        assert!(copy_capped(std::io::Cursor::new(vec![0u8; 100]), &dest, 10, 0, &NOOP, &cancel).is_err());
        assert!(!dest.exists());
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
        assert_eq!(copy_capped(std::io::Cursor::new(vec![1u8; 10]), &dest, 10, 0, &NOOP, &cancel).unwrap(), 10);
    }
}
