//! Google Drive.

use super::*;

pub(super) const FOLDER_MIME: &str = "application/vnd.google-apps.folder";

pub(super) fn gdrive_id(s: &str) -> Result<String> {
    let s = s.trim();
    if !s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_')) {
        bail!("invalid Google Drive id");
    }
    Ok(s.to_string())
}

pub(super) fn gdrive_list(ctx: &UploadContext, dir: &str) -> Result<Vec<RemoteEntry>> {
    let folder = if dir.is_empty() {
        let f = ctx.opt("folder_id");
        if f.trim().is_empty() { "root".to_string() } else { gdrive_id(&f)? }
    } else {
        gdrive_id(dir)?
    };
    let auth = bearer(ctx, "google_drive", &oauth::GOOGLE_DRIVE)?;
    let api = ctx.api("https://www.googleapis.com");
    let q = format!("'{folder}' in parents and trashed = false");
    let fields = "nextPageToken,files(id,name,mimeType,size,modifiedTime,webViewLink)";
    let direct = ctx.opt_bool("direct", false);
    let mut out = Vec::new();
    let mut page: Option<String> = None;
    for n in 1..=100 {
        ctx.check_cancel()?;
        let mut u = format!(
            "{api}/drive/v3/files?q={}&fields={}&pageSize=1000&orderBy=folder,name&supportsAllDrives=true&includeItemsFromAllDrives=true",
            pct(&q),
            pct(fields)
        );
        if let Some(p) = &page {
            u.push_str(&format!("&pageToken={}", pct(p)));
        }
        let r = ctx.send(Request::get(u).header("Authorization", auth.clone()))?;
        if !r.is_success() {
            bail!("Google Drive listing failed (HTTP {}): {}", r.status, snippet(&r.body));
        }
        let v = r.json()?;
        for f in v["files"].as_array().into_iter().flatten() {
            let (Some(id), Some(name)) = (f["id"].as_str(), f["name"].as_str()) else { continue };
            let is_dir = f["mimeType"].as_str() == Some(FOLDER_MIME);
            let public_url = if is_dir {
                None
            } else if direct {
                Some(format!("https://drive.google.com/uc?export=download&id={}", pct(id)))
            } else {
                Some(f["webViewLink"].as_str().map(str::to_string).unwrap_or_else(|| format!("https://drive.google.com/file/d/{}/view", pct(id))))
            };
            out.push(RemoteEntry {
                name: name.to_string(),
                path: id.to_string(),
                is_dir,
                size: if is_dir { None } else { num(&f["size"]) },
                modified: f["modifiedTime"].as_str().and_then(parse_rfc3339),
                public_url,
            });
        }
        page = v["nextPageToken"].as_str().map(str::to_string);
        if page.is_none() {
            break;
        }
        next_page("google_drive", n, out.len());
    }
    Ok(out)
}

pub(super) fn gdrive_delete(ctx: &UploadContext, id: &str) -> Result<()> {
    let auth = bearer(ctx, "google_drive", &oauth::GOOGLE_DRIVE)?;
    let api = ctx.api("https://www.googleapis.com");
    let m = ctx.send(Request::get(format!("{api}/drive/v3/files/{}?fields=mimeType&supportsAllDrives=true", pct(id))).header("Authorization", auth.clone()))?;
    if !m.is_success() {
        bail!("Google Drive: cannot find the file (HTTP {})", m.status);
    }
    if m.json()?["mimeType"].as_str() == Some(FOLDER_MIME) {
        bail!("folders cannot be deleted from the browser");
    }
    // Move to the trash (recoverable) rather than deleting permanently.
    let r = ctx.send(
        Request::new(Method::PATCH, format!("{api}/drive/v3/files/{}?supportsAllDrives=true", pct(id)))
            .header("Authorization", auth)
            .json(&serde_json::json!({"trashed": true})),
    )?;
    if !r.is_success() {
        bail!("Google Drive delete failed (HTTP {}): {}", r.status, snippet(&r.body));
    }
    Ok(())
}

pub(super) fn gdrive_download(ctx: &UploadContext, id: &str, dest: &Path) -> Result<()> {
    let auth = bearer(ctx, "google_drive", &oauth::GOOGLE_DRIVE)?;
    let api = ctx.api("https://www.googleapis.com");
    http_download(ctx, Request::get(format!("{api}/drive/v3/files/{}?alt=media&supportsAllDrives=true", pct(id))).header("Authorization", auth), dest)
        .context("Google Drive download (Google Docs files cannot be downloaded directly)")
}
