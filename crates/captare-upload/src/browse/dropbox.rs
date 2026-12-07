//! Dropbox.

use super::*;

pub(super) fn dropbox_path(path: &str) -> String {
    if path.is_empty() { String::new() } else { format!("/{path}") }
}

pub(super) fn dropbox_list(ctx: &UploadContext, dir: &str) -> Result<Vec<RemoteEntry>> {
    let auth = bearer(ctx, "dropbox", &oauth::DROPBOX)?;
    let api = ctx.api("https://api.dropboxapi.com");
    let mut out = Vec::new();
    let mut cursor: Option<String> = None;
    for n in 1..=100 {
        ctx.check_cancel()?;
        let req = match &cursor {
            None => Request::post(format!("{api}/2/files/list_folder")).json(&serde_json::json!({"path": dropbox_path(dir), "limit": 2000})),
            Some(c) => Request::post(format!("{api}/2/files/list_folder/continue")).json(&serde_json::json!({"cursor": c})),
        };
        let r = ctx.send(req.header("Authorization", auth.clone()))?;
        if !r.is_success() {
            bail!("Dropbox listing failed (HTTP {}): {}", r.status, snippet(&r.body));
        }
        let v = r.json()?;
        for e in v["entries"].as_array().into_iter().flatten() {
            let tag = e[".tag"].as_str().unwrap_or_default();
            if tag != "file" && tag != "folder" {
                continue;
            }
            let Some(name) = e["name"].as_str() else { continue };
            let path = e["path_display"].as_str().map(|p| p.trim_start_matches('/').to_string()).unwrap_or_else(|| join(dir, name));
            out.push(RemoteEntry {
                name: name.to_string(),
                path,
                is_dir: tag == "folder",
                size: if tag == "file" { num(&e["size"]) } else { None },
                modified: e["server_modified"].as_str().and_then(parse_rfc3339),
                public_url: None,
            });
        }
        if v["has_more"].as_bool() != Some(true) {
            break;
        }
        cursor = v["cursor"].as_str().map(str::to_string);
        if cursor.is_none() {
            log::warn!("dropbox: there are more entries, but no way to get them was sent");
            break;
        }
        next_page("dropbox", n, out.len());
    }
    Ok(out)
}

pub(super) fn dropbox_delete(ctx: &UploadContext, path: &str) -> Result<()> {
    let auth = bearer(ctx, "dropbox", &oauth::DROPBOX)?;
    let api = ctx.api("https://api.dropboxapi.com");
    let meta = ctx.send(
        Request::post(format!("{api}/2/files/get_metadata")).header("Authorization", auth.clone()).json(&serde_json::json!({"path": dropbox_path(path)})),
    )?;
    if !meta.is_success() {
        bail!("Dropbox: cannot find {path:?}: {}", snippet(&meta.body));
    }
    if meta.json()?[".tag"].as_str() == Some("folder") {
        bail!("folders cannot be deleted from the browser");
    }
    let r = ctx.send(Request::post(format!("{api}/2/files/delete_v2")).header("Authorization", auth).json(&serde_json::json!({"path": dropbox_path(path)})))?;
    if !r.is_success() {
        bail!("Dropbox delete failed (HTTP {}): {}", r.status, snippet(&r.body));
    }
    Ok(())
}

pub(super) fn dropbox_download(ctx: &UploadContext, path: &str, dest: &Path) -> Result<()> {
    let auth = bearer(ctx, "dropbox", &oauth::DROPBOX)?;
    let content = ctx.api("https://content.dropboxapi.com");
    let arg = crate::builtin::cloud::dropbox_arg(&serde_json::json!({"path": dropbox_path(path)}));
    http_download(ctx, Request::post(format!("{content}/2/files/download")).header("Authorization", auth).header("Dropbox-API-Arg", arg), dest)
        .context("Dropbox download")
}
