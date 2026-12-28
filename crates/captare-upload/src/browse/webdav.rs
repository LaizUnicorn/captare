//! WebDAV.

use super::*;

pub(super) fn webdav_auth(ctx: &UploadContext) -> Result<String> {
    let pass = need(ctx.secret("webdav", "password"), "WebDAV password")?;
    Ok(format!("Basic {}", base64::engine::general_purpose::STANDARD.encode(format!("{}:{pass}", ctx.opt("username")))))
}

pub(super) fn webdav_url(ctx: &UploadContext, path: &str) -> String {
    let root = base(&ctx.opt("url"));
    if path.is_empty() { format!("{root}/") } else { format!("{root}/{}", encode_path(path)) }
}

pub(super) fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let hex = if b[i] == b'%' && i + 2 < b.len() { std::str::from_utf8(&b[i + 1..i + 3]).ok() } else { None };
        if let Some(v) = hex.and_then(|h| u8::from_str_radix(h, 16).ok()) {
            out.push(v);
            i += 3;
            continue;
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

pub(super) const PROPFIND_BODY: &str = r#"<?xml version="1.0" encoding="utf-8"?><d:propfind xmlns:d="DAV:"><d:prop><d:resourcetype/><d:getcontentlength/><d:getlastmodified/></d:prop></d:propfind>"#;

pub(super) fn propfind(ctx: &UploadContext, path: &str, depth: &str) -> Result<Vec<RemoteEntry>> {
    let url = if path.is_empty() { webdav_url(ctx, "") } else { format!("{}/", webdav_url(ctx, path)) };
    let r = ctx.send(
        Request::new(Method::from_bytes(b"PROPFIND")?, url.clone())
            .header("Authorization", webdav_auth(ctx)?)
            .header("Depth", depth)
            .header("Content-Type", "application/xml; charset=utf-8")
            .body(crate::http::Body::Bytes(PROPFIND_BODY.as_bytes().to_vec())),
    )?;
    if r.status != 207 && !r.is_success() {
        bail!("WebDAV listing failed (HTTP {}): {}", r.status, snippet(&r.body));
    }
    let root_path = url::Url::parse(&webdav_url(ctx, "")).map(|u| percent_decode(u.path())).unwrap_or_default();
    let root_path = root_path.trim_end_matches('/').to_string();
    let doc = Xml::parse(&r.body)?;
    let public_tpl = ctx.opt("public_url");
    let nextcloud = !ctx.opt("nextcloud_server").trim().is_empty();
    let mut out = Vec::new();
    let mut outside = 0;
    for resp in doc.root().all("response") {
        let Some(href) = resp.text_of("href") else { continue };
        let href_path = match url::Url::parse(href) {
            Ok(u) => percent_decode(u.path()),
            Err(_) => percent_decode(href),
        };
        let Some(rel) = href_path.strip_prefix(&root_path).filter(|r| r.is_empty() || r.starts_with('/')) else {
            outside += 1;
            continue;
        };
        let rel = rel.trim_matches('/').to_string();
        if rel == path || segments(&rel).is_err() {
            continue;
        }
        let mut is_dir = false;
        let mut size = None;
        let mut modified = None;
        for ps in resp.all("propstat") {
            if ps.text_of("status").is_some_and(|s| !s.contains(" 200")) {
                continue;
            }
            if let Some(p) = ps.child("prop") {
                is_dir |= p.child("resourcetype").is_some_and(|t| t.child("collection").is_some());
                size = size.or_else(|| p.text_of("getcontentlength").and_then(|s| s.parse().ok()));
                modified = modified.or_else(|| p.text_of("getlastmodified").and_then(parse_rfc2822));
            }
        }
        let public_url = if is_dir || nextcloud {
            None
        } else if public_tpl.trim().is_empty() {
            Some(webdav_url(ctx, &rel))
        } else {
            Some(public_tpl.replace("{path}", &encode_path(&rel)))
        };
        out.push(RemoteEntry { name: file_name_of(&rel), path: rel, is_dir, size: if is_dir { None } else { size }, modified, public_url });
    }
    if outside > 0 {
        log::debug!("webdav: {outside} entries left out, their paths are not below the configured address");
    }
    Ok(out)
}

/// The size the server says the file at `path` has (`None`: it doesn't say).
pub(crate) fn webdav_size(ctx: &UploadContext, path: &str) -> Result<Option<u64>> {
    let r = ctx.send(
        Request::new(Method::from_bytes(b"PROPFIND")?, webdav_url(ctx, path))
            .header("Authorization", webdav_auth(ctx)?)
            .header("Depth", "0")
            .header("Content-Type", "application/xml; charset=utf-8")
            .body(crate::http::Body::Bytes(PROPFIND_BODY.as_bytes().to_vec())),
    )?;
    if r.status != 207 {
        return Ok(None);
    }
    let doc = Xml::parse(&r.body)?;
    let size = doc.root().all("response").flat_map(|resp| resp.all("propstat")).filter(|ps| ps.text_of("status").is_none_or(|s| s.contains(" 200"))).find_map(|ps| ps.child("prop")?.text_of("getcontentlength")?.parse().ok());
    Ok(size)
}

pub(super) fn webdav_list(ctx: &UploadContext, dir: &str) -> Result<Vec<RemoteEntry>> {
    propfind(ctx, dir, "1")
}

pub(super) fn webdav_delete(ctx: &UploadContext, path: &str) -> Result<()> {
    // DELETE on a collection is recursive: make sure it is a file first.
    let r = ctx.send(
        Request::new(Method::from_bytes(b"PROPFIND")?, webdav_url(ctx, path))
            .header("Authorization", webdav_auth(ctx)?)
            .header("Depth", "0")
            .header("Content-Type", "application/xml; charset=utf-8")
            .body(crate::http::Body::Bytes(PROPFIND_BODY.as_bytes().to_vec())),
    )?;
    if r.status != 207 && !r.is_success() {
        bail!("WebDAV: cannot check {path:?} (HTTP {})", r.status);
    }
    let doc = Xml::parse(&r.body)?;
    let is_dir = doc.root().all("response").any(|resp| {
        resp.all("propstat").any(|ps| ps.child("prop").and_then(|p| p.child("resourcetype")).is_some_and(|t| t.child("collection").is_some()))
    });
    if is_dir {
        bail!("folders cannot be deleted from the browser");
    }
    let r = ctx.send(Request::new(Method::DELETE, webdav_url(ctx, path)).header("Authorization", webdav_auth(ctx)?))?;
    if !r.is_success() {
        bail!("WebDAV delete failed (HTTP {}): {}", r.status, snippet(&r.body));
    }
    Ok(())
}

pub(super) fn webdav_download(ctx: &UploadContext, path: &str, dest: &Path) -> Result<()> {
    http_download(ctx, Request::get(webdav_url(ctx, path)).header("Authorization", webdav_auth(ctx)?), dest).context("WebDAV download")
}
