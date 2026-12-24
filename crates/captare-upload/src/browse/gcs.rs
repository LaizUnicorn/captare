//! Google Cloud Storage.

use super::*;

pub(super) fn gcs_bucket(ctx: &UploadContext) -> Result<String> {
    let bucket = ctx.opt("bucket");
    if bucket.is_empty() || !bucket.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.')) {
        bail!("invalid bucket name");
    }
    Ok(bucket)
}

pub(super) fn bearer(ctx: &UploadContext, id: &str, p: &oauth::Provider) -> Result<String> {
    let (token, updated) = oauth::bearer(ctx, id, p)?;
    remember(updated);
    Ok(format!("Bearer {token}"))
}

pub(super) fn gcs_public(ctx: &UploadContext, bucket: &str, key: &str) -> String {
    let enc = encode_path(key);
    let custom = ctx.opt("public_url");
    if custom.trim().is_empty() { format!("https://storage.googleapis.com/{bucket}/{enc}") } else { format!("{}/{enc}", base(&custom)) }
}

/// The entries of `dir` whose names begin with `start`.
pub(super) fn gcs_list(ctx: &UploadContext, dir: &str, start: &str) -> Result<Vec<RemoteEntry>> {
    let bucket = gcs_bucket(ctx)?;
    let auth = bearer(ctx, "gcs", &oauth::GOOGLE_STORAGE)?;
    let api = ctx.api("https://storage.googleapis.com");
    let prefix = if dir.is_empty() { start.to_string() } else { format!("{dir}/{start}") };
    let mut out = Vec::new();
    let mut page: Option<String> = None;
    for n in 1..=100 {
        ctx.check_cancel()?;
        let mut u = format!("{api}/storage/v1/b/{}/o?delimiter=%2F&prefix={}", pct(&bucket), pct(&prefix));
        if let Some(p) = &page {
            u.push_str(&format!("&pageToken={}", pct(p)));
        }
        let r = ctx.send(Request::get(u).header("Authorization", auth.clone()))?;
        if !r.is_success() {
            bail!("Google Cloud Storage listing failed (HTTP {}): {}", r.status, snippet(&r.body));
        }
        let v = r.json()?;
        for p in v["prefixes"].as_array().into_iter().flatten().filter_map(|p| p.as_str()) {
            let path = p.trim_end_matches('/').to_string();
            if !path.is_empty() && path != dir {
                out.push(RemoteEntry { name: file_name_of(&path), path, is_dir: true, size: None, modified: None, public_url: None });
            }
        }
        for it in v["items"].as_array().into_iter().flatten() {
            let Some(name) = it["name"].as_str() else { continue };
            if name.ends_with('/') {
                continue;
            }
            out.push(RemoteEntry {
                name: file_name_of(name),
                path: name.to_string(),
                is_dir: false,
                size: num(&it["size"]),
                modified: it["updated"].as_str().and_then(parse_rfc3339),
                public_url: Some(gcs_public(ctx, &bucket, name)),
            });
        }
        page = v["nextPageToken"].as_str().map(str::to_string);
        if page.is_none() {
            break;
        }
        next_page("gcs", n, out.len());
    }
    Ok(out)
}

pub(super) fn gcs_object_url(ctx: &UploadContext, key: &str) -> Result<String> {
    let bucket = gcs_bucket(ctx)?;
    Ok(format!("{}/storage/v1/b/{}/o/{}", ctx.api("https://storage.googleapis.com"), pct(&bucket), pct(key)))
}

pub(super) fn gcs_delete(ctx: &UploadContext, key: &str) -> Result<()> {
    let auth = bearer(ctx, "gcs", &oauth::GOOGLE_STORAGE)?;
    let r = ctx.send(Request::new(Method::DELETE, gcs_object_url(ctx, key)?).header("Authorization", auth))?;
    if !r.is_success() {
        bail!("Google Cloud Storage delete failed (HTTP {}): {}", r.status, snippet(&r.body));
    }
    Ok(())
}

pub(super) fn gcs_download(ctx: &UploadContext, key: &str, dest: &Path) -> Result<()> {
    let auth = bearer(ctx, "gcs", &oauth::GOOGLE_STORAGE)?;
    http_download(ctx, Request::get(format!("{}?alt=media", gcs_object_url(ctx, key)?)).header("Authorization", auth), dest)
        .context("Google Cloud Storage download")
}
