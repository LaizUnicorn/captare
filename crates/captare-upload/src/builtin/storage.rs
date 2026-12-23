//! Self-managed storage: S3-compatible object storage, WebDAV (Nextcloud/ownCloud) and
//! a local directory served by your own web server.

use std::io::Read as _;

use anyhow::{anyhow, bail, Context, Result};
use base64::Engine;
use captare_core::config::Secrets;
use captare_core::naming::{self, NameContext};
use ureq::http::Method;

use super::{base, failed, json_str, need};
use crate::http::{pct, snippet, Request};
use crate::sigv4::{self, Credentials};
use crate::transfer::PartFile;
use crate::FieldKind::*;
use crate::{has_fields, DataKind, SettingField, UploadContext, UploadData, UploadResult, Uploader};

const ALL_FILES: &[DataKind] = &[DataKind::Image, DataKind::File, DataKind::Text];

/// Expand a directory template (naming tokens) into sanitized path segments.
fn dir_segments(template: &str) -> Vec<String> {
    naming::expand(template, &NameContext::default())
        .split(['/', '\\'])
        .filter(|s| !s.is_empty() && *s != "." && *s != "..")
        .map(captare_core::fsutil::sanitize_file_name)
        .collect()
}

pub(crate) fn object_key(template: &str, name: &str) -> String {
    let mut segs = dir_segments(template);
    segs.push(captare_core::fsutil::sanitize_file_name(name));
    segs.join("/")
}

pub(crate) fn encode_key(key: &str) -> String {
    key.split('/').map(pct).collect::<Vec<_>>().join("/")
}

// ------------------------------------------------------------------------------ S3

pub struct S3;

impl Uploader for S3 {
    fn category(&self) -> crate::Category {
        crate::Category::Storage
    }
    fn id(&self) -> String {
        "s3".into()
    }
    fn name(&self) -> String {
        "S3-compatible storage".into()
    }
    fn kinds(&self) -> Vec<DataKind> {
        ALL_FILES.to_vec()
    }
    fn fields(&self) -> Vec<SettingField> {
        vec![
            SettingField::new("endpoint", "Endpoint", Text)
                .default("s3.amazonaws.com")
                .help("AWS: s3.<region>.amazonaws.com · R2: <account>.r2.cloudflarestorage.com · B2: s3.<region>.backblazeb2.com · MinIO: https://minio.local:9000"),
            SettingField::new("region", "Storage Region", Text).default("us-east-1").help("Use \"auto\" for Cloudflare R2."),
            SettingField::new("bucket", "Bucket", Text),
            SettingField::new("access_key", "Access Key ID", Secret),
            SettingField::new("secret_key", "Secret Access Key", Secret),
            SettingField::new("path", "Object Path", Text).default("%y/%mo").help("Folder template; name tokens like %y, %mo, %d are supported."),
            SettingField::new("public_url", "Public URL Base (optional)", Text).help("e.g. https://cdn.example.com - the object key is appended."),
            SettingField::new("path_style", "Path-style Requests", Bool).default("false"),
            SettingField::new("public_read", "Set Public-read ACL", Bool).default("false"),
            SettingField::new("storage_class", "Storage Class", Choice(vec!["".into(), "STANDARD".into(), "STANDARD_IA".into(), "ONEZONE_IA".into(), "INTELLIGENT_TIERING".into(), "REDUCED_REDUNDANCY".into(), "GLACIER_IR".into()])).default(""),
            SettingField::new("signed_url_expiry", "Presigned Link Lifetime (seconds, 0 = off)", Number)
                .default("0")
                .help("Return a time-limited presigned GET link (max 604800 = 7 days) for private buckets."),
            SettingField::new("remove_extension", "Remove Extension from Object Name", Bool).default("false"),
        ]
    }
    fn is_configured(&self, o: &toml::Table, s: &Secrets) -> bool {
        has_fields("s3", o, s, &["access_key", "secret_key"], &["bucket"])
    }
    fn upload(&self, ctx: &UploadContext, data: &UploadData) -> Result<UploadResult> {
        let access = need(ctx.secret("s3", "access_key"), "S3 access key")?;
        let secret = need(ctx.secret("s3", "secret_key"), "S3 secret key")?;
        let bucket = ctx.opt("bucket");
        if bucket.is_empty() || !bucket.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | '_')) {
            bail!("invalid S3 bucket name");
        }
        let region = ctx.opt_or("region", "us-east-1");
        let endpoint = ctx.opt_or("endpoint", "s3.amazonaws.com");
        let (scheme, host) = match endpoint.trim().split_once("://") {
            Some((s, h)) => (s.to_string(), h.trim_end_matches('/').to_string()),
            None => ("https".to_string(), endpoint.trim().trim_end_matches('/').to_string()),
        };
        if host.contains('/') || host.is_empty() {
            bail!("S3 endpoint must be a host name, e.g. s3.amazonaws.com");
        }
        let name = if ctx.opt_bool("remove_extension", false) {
            std::path::Path::new(data.name()).file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| data.name().to_string())
        } else {
            data.name().to_string()
        };
        let key = object_key(&ctx.opt_explicit("path", "%y/%mo"), &name);
        let enc = encode_key(&key);
        let path_style = ctx.opt_bool("path_style", false) || bucket.contains('.');
        let (url_host, uri) =
            if path_style { (host.clone(), format!("/{bucket}/{enc}")) } else { (format!("{bucket}.{host}"), format!("/{enc}")) };
        let url = format!("{scheme}://{url_host}{uri}");
        let parsed = crate::http::validate_url(&url, ctx.settings.allow_insecure_http)?;
        let host_header = match parsed.port() {
            Some(p) => format!("{}:{p}", parsed.host_str().unwrap_or_default()),
            None => parsed.host_str().unwrap_or_default().to_string(),
        };

        let payload = match data {
            UploadData::File { path, .. } => sigv4::sha256_file(path).context("hashing file")?,
            UploadData::Bytes { data, .. } => sigv4::sha256_hex(data),
            UploadData::Text { text, .. } => sigv4::sha256_hex(text.as_bytes()),
            UploadData::Url(_) => bail!("S3 cannot store URLs"),
        };
        let now = chrono::Utc::now();
        let amz_date = now.format("%Y%m%dT%H%M%SZ").to_string();
        let mime = data.mime().to_string();
        let mut signed: Vec<(&str, String)> = vec![
            ("content-type", mime.clone()),
            ("host", host_header),
            ("x-amz-content-sha256", payload.clone()),
            ("x-amz-date", amz_date),
        ];
        if ctx.opt_bool("public_read", false) {
            signed.push(("x-amz-acl", "public-read".into()));
        }
        let sc = ctx.opt("storage_class");
        if !sc.trim().is_empty() {
            signed.push(("x-amz-storage-class", sc.trim().to_string()));
        }
        let hdrs: Vec<(&str, &str)> = signed.iter().map(|(k, v)| (*k, v.as_str())).collect();
        let creds = Credentials { access_key: access, secret_key: secret, region: &region, service: "s3" };
        let auth = sigv4::authorization(&creds, "PUT", &uri, &[], &hdrs, &payload, now);

        let mut req = Request::put(url.clone()).header("Authorization", auth).body(data.as_body());
        for (k, v) in signed.iter().filter(|(k, _)| *k != "host") {
            req = req.header(*k, v.clone());
        }
        log::debug!(
            "s3: storing {} in bucket {bucket} at {host} (region {region}, {}, {} access, storage class {})",
            enc,
            if path_style { "bucket in the path" } else { "bucket in the host name" },
            if ctx.opt_bool("public_read", false) { "public" } else { "default" },
            if sc.trim().is_empty() { "default" } else { sc.trim() }
        );
        let resp = ctx.send(req)?;
        if !resp.is_success() {
            let code = crate::syntax::xml_path(&resp.body, "//Message").unwrap_or_else(|_| snippet(&resp.body));
            // Answered with 400, but only for now: too slow, or damaged on the way.
            let again = resp.status == 400 && ["RequestTimeout", "BadDigest", "XAmzContentSHA256Mismatch", "IncompleteBody"].iter().any(|c| resp.body.contains(&format!("<Code>{c}<")));
            return Err(failed(if again { 503 } else { resp.status }, format!("S3 upload failed (HTTP {}): {code}", resp.status)));
        }
        let public = ctx.opt("public_url");
        let expiry: u64 = ctx.opt("signed_url_expiry").trim().parse().unwrap_or(0);
        if expiry > 0 {
            log::debug!("s3: making a signed link that works for {} s", expiry.min(604_800));
        }
        let final_url = if expiry > 0 {
            let host_header = parsed.host_str().unwrap_or_default().to_string()
                + &parsed.port().map(|p| format!(":{p}")).unwrap_or_default();
            let q = sigv4::presign_query(&creds, "GET", &uri, &host_header, expiry.min(604_800), chrono::Utc::now());
            format!("{url}?{q}")
        } else if public.trim().is_empty() {
            url
        } else {
            format!("{}/{enc}", base(&public))
        };
        let mut r = UploadResult::with_url("S3", final_url, &resp.body);
        // Deleted like in the remote browser, by its key.
        r.handle = crate::remote::handle([("path", Some(key))]);
        Ok(r)
    }
}

// ------------------------------------------------------------------------------ WebDAV

pub struct WebDav;

fn basic(user: &str, pass: &str) -> String {
    format!("Basic {}", base64::engine::general_purpose::STANDARD.encode(format!("{user}:{pass}")))
}

impl Uploader for WebDav {
    fn category(&self) -> crate::Category {
        crate::Category::SelfHosted
    }
    fn id(&self) -> String {
        "webdav".into()
    }
    fn name(&self) -> String {
        "WebDAV / Nextcloud".into()
    }
    fn kinds(&self) -> Vec<DataKind> {
        ALL_FILES.to_vec()
    }
    fn fields(&self) -> Vec<SettingField> {
        vec![
            SettingField::new("url", "WebDAV URL", Text)
                .help("Nextcloud: https://cloud.example/remote.php/dav/files/<user>"),
            SettingField::new("username", "Username", Text),
            SettingField::new("password", "Password / App Password", Secret),
            SettingField::new("path", "Folder", Text).default("Captare/%y-%mo"),
            SettingField::new("public_url", "Public URL Template (optional)", Text)
                .help("e.g. https://files.example/{path} - {path} is the uploaded path."),
            SettingField::new("nextcloud_server", "Nextcloud Server (create share link)", Text)
                .help("e.g. https://cloud.example - leave empty for plain WebDAV."),
            SettingField::new("nextcloud_direct", "Direct Link to File (append /preview)", Bool).default("false"),
        ]
    }
    fn is_configured(&self, o: &toml::Table, s: &Secrets) -> bool {
        has_fields("webdav", o, s, &["password"], &["url", "username"])
    }
    fn upload(&self, ctx: &UploadContext, data: &UploadData) -> Result<UploadResult> {
        let root = base(&ctx.opt("url"));
        let user = ctx.opt("username");
        let auth = basic(&user, need(ctx.secret("webdav", "password"), "WebDAV password")?);
        let segs = dir_segments(&ctx.opt_explicit("path", "Captare/%y-%mo"));
        // Create folders (ignore "already exists").
        let mut cur = root.clone();
        for s in &segs {
            cur = format!("{cur}/{}", pct(s));
            let r = ctx.send(Request::new(Method::from_bytes(b"MKCOL")?, cur.clone()).header("Authorization", auth.clone()))?;
            if !(r.is_success() || matches!(r.status, 405 | 409 | 301)) {
                return Err(failed(r.status, format!("WebDAV: cannot create folder (HTTP {})", r.status)));
            }
            match r.status {
                405 | 301 => log::debug!("webdav: folder {s} exists (HTTP {})", r.status),
                409 => log::debug!("webdav: folder {s} not created, its parent is missing or cannot be changed (HTTP 409), going on"),
                _ => log::debug!("webdav: created folder {s}"),
            }
        }
        // The folders just made: expanded again, a random or time token would name others.
        let mut segs = segs;
        segs.push(captare_core::fsutil::sanitize_file_name(data.name()));
        let rel = segs.join("/");
        let target = format!("{root}/{}", encode_key(&rel));
        let resp = ctx.send(
            Request::put(target.clone())
                .header("Authorization", auth.clone())
                .header("Content-Type", data.mime().to_string())
                .body(data.as_body()),
        )?;
        if !resp.is_success() {
            // 423: locked for now.
            let status = if resp.status == 423 { 503 } else { resp.status };
            return Err(failed(status, format!("WebDAV upload failed (HTTP {}): {}", resp.status, snippet(&resp.body))));
        }
        match crate::browse::webdav_size(ctx, &rel) {
            Ok(stored) => super::check_stored("The WebDAV server", data.len(), stored)?,
            Err(e) if crate::is_cancelled(&e) => log::debug!("webdav: stopped after the file was stored"),
            Err(e) => log::debug!("webdav: the server doesn't tell the size: {e:#}"),
        }
        log::debug!("webdav: stored {rel} (HTTP {})", resp.status);
        let server = ctx.opt("nextcloud_server");
        let url = if !server.trim().is_empty() {
            log::debug!("webdav: asking Nextcloud for a share link");
            let share_api = format!("{}/ocs/v2.php/apps/files_sharing/api/v1/shares?format=json", base(&server));
            let path = format!("/{rel}");
            let share = || -> Result<String> {
                let r = ctx.send(
                    Request::post(share_api)
                        .header("Authorization", auth)
                        .header("OCS-APIRequest", "true")
                        .header("Accept", "application/json")
                        .form(&[("path", &path), ("shareType", "3")]),
                )?;
                let v = r.json()?;
                let link = json_str(&v, &["ocs", "data", "url"])
                    .ok_or_else(|| anyhow!("Nextcloud did not return a share link: {}", snippet(&r.body)))?;
                Ok(if ctx.opt_bool("nextcloud_direct", false) { format!("{link}/preview") } else { link.to_string() })
            };
            match share() {
                Ok(link) => link,
                Err(e) => {
                    // The file is stored; only the link is missing.
                    let mut r = UploadResult { host: "WebDAV".into(), response: crate::truncate(&resp.body, 4096), ..Default::default() };
                    r.warn("creating the share link failed", &e);
                    return Ok(r);
                }
            }
        } else {
            let tpl = ctx.opt("public_url");
            if tpl.trim().is_empty() { target } else { tpl.replace("{path}", &encode_key(&rel)) }
        };
        let mut r = UploadResult::with_url("WebDAV", url, &resp.body);
        r.handle = crate::remote::handle([("path", Some(rel))]);
        Ok(r)
    }
}

// ------------------------------------------------------------------------------ Local / shared folder

/// Copy into a directory (local web root, or a mounted SMB/NFS share) and build a URL.
pub struct LocalFolder {
    pub id: &'static str,
    pub name: &'static str,
    pub dir_label: &'static str,
    pub dir_help: &'static str,
    pub url_help: &'static str,
    pub url_required: bool,
}

pub fn localhost() -> LocalFolder {
    LocalFolder {
        id: "localhost",
        name: "Local web folder",
        dir_label: "Directory",
        dir_help: "Folder served by your web server, e.g. /srv/http/i",
        url_help: "Public URL of that folder, e.g. https://example.com/i",
        url_required: true,
    }
}

impl Uploader for LocalFolder {
    fn id(&self) -> String {
        self.id.into()
    }
    fn name(&self) -> String {
        self.name.into()
    }
    fn kinds(&self) -> Vec<DataKind> {
        ALL_FILES.to_vec()
    }
    fn category(&self) -> crate::Category {
        crate::Category::SelfHosted
    }
    fn fields(&self) -> Vec<SettingField> {
        vec![
            SettingField::new("directory", self.dir_label, FilePath).help(self.dir_help),
            SettingField::new("url_base", "URL Base", Text).help(self.url_help),
            SettingField::new("path", "Sub-folder", Text).default(""),
        ]
    }
    fn is_configured(&self, o: &toml::Table, s: &Secrets) -> bool {
        if self.url_required { has_fields(self.id, o, s, &[], &["directory", "url_base"]) } else { has_fields(self.id, o, s, &[], &["directory"]) }
    }
    fn upload(&self, ctx: &UploadContext, data: &UploadData) -> Result<UploadResult> {
        let dir = captare_core::fsutil::expand_home(&ctx.opt("directory"));
        if !dir.is_dir() {
            bail!("directory {} does not exist (is the share mounted?)", dir.display());
        }
        let rel = object_key(&ctx.opt("path"), data.name());
        let target = captare_core::fsutil::safe_join(&dir, &rel)?;
        if let Some(parent) = target.parent() {
            if !parent.is_dir() {
                log::debug!("{}: creating folder {}", self.id, parent.display());
            }
            std::fs::create_dir_all(parent).with_context(|| format!("cannot create {}", parent.display()))?;
        }
        let start = std::time::Instant::now();
        let written = match data {
            // Under its name only once it is whole and on the disk.
            UploadData::File { .. } => {
                let mut part = PartFile::create(&target, u64::MAX)?;
                let mut r = data.reader()?;
                let total = data.len().unwrap_or(0);
                let mut buf = vec![0u8; 1024 * 1024];
                loop {
                    ctx.check_cancel()?;
                    let n = r.read(&mut buf)?;
                    if n == 0 {
                        break;
                    }
                    part.write(&buf[..n])?;
                    (ctx.progress)(part.written, total);
                }
                let sent = part.written;
                let p = part.commit_unique()?;
                super::check_stored(self.name, Some(sent), Some(std::fs::metadata(&p)?.len()))?;
                p
            }
            UploadData::Bytes { data, .. } => captare_core::fsutil::write_unique(&target, data)?,
            UploadData::Text { text, .. } => captare_core::fsutil::write_unique(&target, text.as_bytes())?,
            UploadData::Url(_) => bail!("cannot store a URL"),
        };
        log::debug!("{}: written to {} in {} ms", self.id, written.display(), start.elapsed().as_millis());
        if written != target {
            log::debug!("{}: {} was taken, another name is used", self.id, target.display());
        }
        let rel_written = written.strip_prefix(&dir).unwrap_or(&written);
        let rel_url = rel_written
            .components()
            .map(|c| pct(&c.as_os_str().to_string_lossy()))
            .collect::<Vec<_>>()
            .join("/");
        let url_base = ctx.opt("url_base");
        let mut r = UploadResult { host: self.name.into(), response: format!("Saved to {}", written.display()), ..Default::default() };
        r.remote_name = written.file_name().map(|n| n.to_string_lossy().into_owned());
        let rel_path = rel_written.components().map(|c| c.as_os_str().to_string_lossy().into_owned()).collect::<Vec<_>>().join("/");
        r.handle = crate::remote::handle([("path", Some(rel_path))]);
        if !url_base.trim().is_empty() {
            r.url = Some(format!("{}/{rel_url}", base(&url_base)));
        }
        Ok(r)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_are_safe() {
        assert_eq!(object_key("a/../b/./c", "x y.png"), "a/b/c/x y.png");
        assert_eq!(encode_key("a b/c+d.png"), "a%20b/c%2Bd.png");
        assert_eq!(object_key("", "../../etc/passwd"), "_.._etc_passwd");
    }
}
