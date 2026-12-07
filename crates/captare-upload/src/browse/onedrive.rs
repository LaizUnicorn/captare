//! OneDrive.

use super::*;

pub(super) fn onedrive_item(graph: &str, path: &str) -> String {
    if path.is_empty() { format!("{graph}/v1.0/me/drive/root") } else { format!("{graph}/v1.0/me/drive/root:/{}:", encode_path(path)) }
}

pub(super) fn onedrive_list(ctx: &UploadContext, dir: &str) -> Result<Vec<RemoteEntry>> {
    let auth = bearer(ctx, "onedrive", &oauth::MICROSOFT)?;
    let graph = ctx.api("https://graph.microsoft.com");
    let mut url = format!("{}/children?$top=500", onedrive_item(&graph, dir));
    let mut out = Vec::new();
    for n in 1..=100 {
        ctx.check_cancel()?;
        let r = ctx.send(Request::get(url.clone()).header("Authorization", auth.clone()))?;
        if !r.is_success() {
            bail!("OneDrive listing failed (HTTP {}): {}", r.status, snippet(&r.body));
        }
        let v = r.json()?;
        for it in v["value"].as_array().into_iter().flatten() {
            let Some(name) = it["name"].as_str() else { continue };
            let is_dir = it.get("folder").is_some();
            out.push(RemoteEntry {
                name: name.to_string(),
                path: join(dir, name),
                is_dir,
                size: if is_dir { None } else { num(&it["size"]) },
                modified: it["lastModifiedDateTime"].as_str().and_then(parse_rfc3339),
                public_url: if is_dir { None } else { it["webUrl"].as_str().map(str::to_string) },
            });
        }
        // Only follow paging links on the API host (they carry our bearer token).
        match v["@odata.nextLink"].as_str() {
            Some(next) if next.starts_with(&format!("{graph}/")) => url = next.to_string(),
            Some(next) => {
                log::warn!("onedrive: the listing stops after page {n}, the next one is on another host: {}", crate::http::redact_url(next));
                break;
            }
            None => break,
        }
        next_page("onedrive", n, out.len());
    }
    Ok(out)
}

pub(super) fn onedrive_delete(ctx: &UploadContext, path: &str) -> Result<()> {
    let auth = bearer(ctx, "onedrive", &oauth::MICROSOFT)?;
    let graph = ctx.api("https://graph.microsoft.com");
    let m = ctx.send(Request::get(onedrive_item(&graph, path)).header("Authorization", auth.clone()))?;
    if !m.is_success() {
        bail!("OneDrive: cannot find {path:?} (HTTP {})", m.status);
    }
    if m.json()?.get("folder").is_some() {
        bail!("folders cannot be deleted from the browser");
    }
    // Goes to the OneDrive recycle bin.
    let r = ctx.send(Request::new(Method::DELETE, onedrive_item(&graph, path)).header("Authorization", auth))?;
    if !r.is_success() {
        bail!("OneDrive delete failed (HTTP {}): {}", r.status, snippet(&r.body));
    }
    Ok(())
}

pub(super) fn onedrive_download(ctx: &UploadContext, path: &str, dest: &Path) -> Result<()> {
    let auth = bearer(ctx, "onedrive", &oauth::MICROSOFT)?;
    let graph = ctx.api("https://graph.microsoft.com");
    // Redirects to a pre-authorized URL on another host; the bearer token is dropped there.
    http_download(ctx, Request::get(format!("{}/content", onedrive_item(&graph, path))).header("Authorization", auth), dest)
        .context("OneDrive download")
}
