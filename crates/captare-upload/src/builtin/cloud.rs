//! OAuth cloud storage: Dropbox, OneDrive, Google Drive, Box, YouTube, Google Cloud
//! Storage. Sign-in uses your own client credentials (see `oauth`).

use anyhow::{anyhow, bail, Context, Result};
use captare_core::config::Secrets;
use ureq::http::Method;

use super::{failed, json_str, storage::object_key};
use crate::http::{pct, snippet, Body, Monitor, Request};
use crate::oauth::{self, Flow, Provider};
use crate::FieldKind::*;
use crate::remote::{handle, ok_or_gone, Done, Remote, RemoteAction};
use crate::transfer::{check_hash, pause};
use crate::{Category, DataKind, SettingField, UploadContext, UploadData, UploadResult, Uploader};

const ALL_FILES: &[DataKind] = &[DataKind::Image, DataKind::File, DataKind::Text];

fn signed_in(id: &str, s: &Secrets) -> bool {
    oauth::is_signed_in(id, s) && s.get(&format!("{id}.client_id")).is_some()
}

fn with_fields(mut base: Vec<SettingField>, extra: Vec<SettingField>) -> Vec<SettingField> {
    base.extend(extra);
    base
}

// ------------------------------------------------------------------------------ Dropbox

pub struct Dropbox;

/// Dropbox-API-Arg must be ASCII: escape everything else as \uXXXX.
pub(crate) fn dropbox_arg(v: &serde_json::Value) -> String {
    let mut out = String::new();
    for c in v.to_string().chars() {
        if c.is_ascii() {
            out.push(c);
        } else {
            let mut buf = [0u16; 2];
            for u in c.encode_utf16(&mut buf) {
                out.push_str(&format!("\\u{u:04x}"));
            }
        }
    }
    out
}

/// Larger files go up in parts of this size, so a lost connection costs only one of them
/// (and a single request may have 150 MB at most).
const DROPBOX_PART: u64 = 16 << 20;

/// Upload `data` with an upload session; `commit` says where it goes. The answer is the
/// one to the last part.
fn dropbox_in_parts(ctx: &UploadContext, content: &str, auth: &str, commit: &serde_json::Value, data: &UploadData) -> Result<crate::http::Response> {
    let size = data.len().unwrap_or(0);
    let stamp = data.stamp()?;
    log::debug!("dropbox: sending {size} bytes in {} parts", size.div_ceil(DROPBOX_PART));
    let mut session = String::new();
    let (mut off, mut tries) = (0, 0);
    loop {
        ctx.check_cancel()?;
        let len = DROPBOX_PART.min(size - off);
        let part = data.range(off, len)?;
        // Changed since the first part: the parts would not belong together.
        data.unchanged_since(stamp)?;
        let last = off + len == size;
        let cursor = serde_json::json!({"session_id": session, "offset": off});
        let (step, arg) = if session.is_empty() {
            ("start", serde_json::json!({"close": false}))
        } else if last {
            ("finish", serde_json::json!({"cursor": cursor, "commit": commit}))
        } else {
            ("append_v2", serde_json::json!({"cursor": cursor, "close": false}))
        };
        let progress = |sent: u64, _: u64| (ctx.progress)(off + sent.min(len), size);
        let r = ctx.http()?.send(
            Request::post(format!("{content}/2/files/upload_session/{step}"))
                .header("Authorization", auth)
                .header("Dropbox-API-Arg", dropbox_arg(&arg))
                .header("Content-Type", "application/octet-stream")
                .body(Body::Bytes(part)),
            &Monitor { progress: &progress, cancel: ctx.cancel },
        );
        let e = match r {
            Ok(r) if r.is_success() => {
                if step == "finish" {
                    return Ok(r);
                }
                if step == "start" {
                    session = json_str(&r.json()?, &["session_id"]).ok_or_else(|| anyhow!("Dropbox: no upload session: {}", snippet(&r.body)))?.to_string();
                }
                off += len;
                tries = 0;
                continue;
            }
            Ok(r) => {
                // The part had arrived and only the answer got lost: go on where Dropbox is.
                let v = r.json().unwrap_or_default();
                let at = ["/error/correct_offset", "/error/lookup_failed/correct_offset"].iter().find_map(|p| v.pointer(p)?.as_u64());
                if let Some(at) = at.filter(|at| *at != off && *at < size && tries < ctx.settings.retries) {
                    log::debug!("dropbox: it has {at} bytes, going on there");
                    off = at;
                    tries += 1;
                    continue;
                }
                failed(r.status, format!("Dropbox upload failed (HTTP {}): {}", r.status, snippet(&r.body)))
            }
            Err(e) => e,
        };
        if tries >= ctx.settings.retries || !crate::is_retryable(&e) {
            return Err(e);
        }
        tries += 1;
        log::warn!("dropbox: a part failed at byte {off}, trying again ({tries}/{}): {e:#}", ctx.settings.retries);
        pause(tries, ctx.cancel)?;
    }
}

impl Uploader for Dropbox {
    fn id(&self) -> String {
        "dropbox".into()
    }
    fn name(&self) -> String {
        "Dropbox".into()
    }
    fn kinds(&self) -> Vec<DataKind> {
        ALL_FILES.to_vec()
    }
    fn category(&self) -> Category {
        Category::Cloud
    }
    fn help_url(&self) -> Option<&'static str> {
        Some("https://www.dropbox.com/developers/apps")
    }
    fn oauth(&self) -> Option<Flow> {
        Some(Flow::OAuth2(&oauth::DROPBOX))
    }
    fn fields(&self) -> Vec<SettingField> {
        with_fields(
            oauth::client_fields("Create an app (Scoped access, App folder or Full Dropbox, permissions files.content.write + sharing.write) at https://www.dropbox.com/developers/apps and copy its App key.", false),
            vec![
                SettingField::new("path", "Folder", Text).default("/Captare/%y-%mo"),
                SettingField::new("share", "Create a Shared Link", Bool).default("true"),
                SettingField::new("direct", "Direct (raw) Link", Bool).default("false"),
            ],
        )
    }
    fn is_configured(&self, _o: &toml::Table, s: &Secrets) -> bool {
        signed_in("dropbox", s)
    }
    fn upload(&self, ctx: &UploadContext, data: &UploadData) -> Result<UploadResult> {
        let (token, updated) = oauth::bearer(ctx, "dropbox", &oauth::DROPBOX)?;
        let auth = format!("Bearer {token}");
        let path = format!("/{}", object_key(ctx.opt_explicit("path", "/Captare/%y-%mo").trim_start_matches('/'), data.name()));
        let arg = serde_json::json!({"path": path, "mode": "add", "autorename": true, "mute": true});
        let content = ctx.api("https://content.dropboxapi.com");
        let resp = if data.len().unwrap_or(0) > DROPBOX_PART {
            dropbox_in_parts(ctx, &content, &auth, &arg, data)?
        } else {
            ctx.send(
                Request::post(format!("{content}/2/files/upload"))
                    .header("Authorization", auth.clone())
                    .header("Dropbox-API-Arg", dropbox_arg(&arg))
                    .header("Content-Type", "application/octet-stream")
                    .body(data.as_body()),
            )?
        };
        if !resp.is_success() {
            return Err(failed(resp.status, format!("Dropbox upload failed (HTTP {}): {}", resp.status, snippet(&resp.body))));
        }
        let answer = resp.json().unwrap_or_default();
        super::check_stored("Dropbox", data.len(), super::json_size(&answer["size"]))?;
        check_hash("Dropbox", super::json_hash(&answer["content_hash"]), || data.dropbox_hash())?;
        let stored = json_str(&answer, &["path_display"]).map(str::to_string).unwrap_or_else(|| {
            log::debug!("dropbox: the answer does not say where the file is, taking the path that was asked for");
            path.clone()
        });
        log::debug!("dropbox: stored as {stored}{}", if stored == path { "" } else { " (not the path that was asked for)" });
        let mut r = UploadResult { host: "Dropbox".into(), response: crate::truncate(&resp.body, 4096), updated_secrets: updated, ..Default::default() };
        // Dropbox may have renamed it ("autorename").
        r.remote_name = stored.rsplit('/').next().map(str::to_string);
        // Deleted like in the remote browser, by its path there.
        r.handle = handle([("path", Some(stored.trim_start_matches('/').to_string()))]);
        // The file is stored: without a link it is still uploaded.
        let share = || -> Result<String> {
            let api = ctx.api("https://api.dropboxapi.com");
            let lr = ctx.send(
                Request::post(format!("{api}/2/sharing/create_shared_link_with_settings"))
                    .header("Authorization", auth.clone())
                    .json(&serde_json::json!({"path": stored, "settings": {"requested_visibility": "public"}})),
            )?;
            let link = if lr.is_success() {
                json_str(&lr.json()?, &["url"]).map(str::to_string)
            } else if lr.body.contains("shared_link_already_exists") {
                log::debug!("dropbox: the file has a share link already, looking it up");
                let l2 = ctx.send(
                    Request::post(format!("{api}/2/sharing/list_shared_links"))
                        .header("Authorization", auth)
                        .json(&serde_json::json!({"path": stored, "direct_only": true})),
                )?;
                l2.json()?.pointer("/links/0/url").and_then(|v| v.as_str()).map(str::to_string)
            } else {
                bail!("HTTP {}: {}", lr.status, snippet(&lr.body));
            };
            link.ok_or_else(|| anyhow!("Dropbox returned no share link"))
        };
        if ctx.opt_bool("share", true) {
            match share() {
                Ok(link) => {
                    r.url = Some(if ctx.opt_bool("direct", false) { link.replace("dl=0", "raw=1") } else { link.clone() });
                    r.handle.extend(handle([("link", Some(link))]));
                }
                Err(e) => r.warn("creating the share link failed", &e),
            }
        }
        Ok(r)
    }
    fn remote_actions(&self, r: &Remote) -> Vec<RemoteAction> {
        // Deleting goes through the remote browser (see `remote::run`).
        if r.get("link").is_some() { vec![RemoteAction::StopSharing] } else { vec![] }
    }
    fn remote_action(&self, ctx: &UploadContext, r: &Remote, _: RemoteAction) -> Result<Done> {
        let (token, _) = oauth::bearer(ctx, "dropbox", &oauth::DROPBOX)?;
        let resp = ctx.send(
            Request::post(format!("{}/2/sharing/revoke_shared_link", ctx.api("https://api.dropboxapi.com")))
                .header("Authorization", format!("Bearer {token}"))
                .json(&serde_json::json!({"url": r.need("link")?})),
        )?;
        // 409 shared_link_not_found: it was ended already.
        if resp.status == 409 && resp.body.contains("shared_link_not_found") {
            return Ok(Done::Done);
        }
        ok_or_gone("Dropbox", &resp, true)?;
        Ok(Done::Done)
    }
}

// ------------------------------------------------------------------------------ OneDrive

pub struct OneDrive;

/// Send `data` to an upload session in parts; one that fails is sent again from where the
/// server is. Returns the stored item.
fn onedrive_parts(ctx: &UploadContext, session: &str, data: &UploadData, size: u64, chunk: u64) -> Result<serde_json::Value> {
    let stamp = data.stamp()?;
    let (mut off, mut tries) = (0, 0);
    loop {
        ctx.check_cancel()?;
        let len = chunk.min(size - off);
        let part = data.range(off, len)?;
        // Changed since the first part: the parts would not belong together.
        data.unchanged_since(stamp)?;
        // The progress of the whole file, not of this part.
        let progress = |sent: u64, _: u64| (ctx.progress)(off + sent.min(len), size);
        // The session URL is pre-authorized: no Authorization header.
        let r = ctx.http()?.send(
            Request::put(session).header("Content-Range", format!("bytes {off}-{}/{size}", off + len - 1)).body(Body::Bytes(part)),
            &Monitor { progress: &progress, cancel: ctx.cancel },
        );
        let e = match r {
            Ok(r) if r.is_success() => {
                off += len;
                tries = 0;
                (ctx.progress)(off, size);
                log::debug!("onedrive: {off} of {size} bytes accepted");
                if off == size {
                    return r.json();
                }
                continue;
            }
            // It has this part already (416): the question below tells where it is.
            Ok(r) => failed(if r.status == 416 { 503 } else { r.status }, format!("OneDrive chunk upload failed (HTTP {}): {}", r.status, snippet(&r.body))),
            Err(e) => e,
        };
        if tries >= ctx.settings.retries || !crate::is_retryable(&e) {
            return Err(e);
        }
        tries += 1;
        log::warn!("onedrive: a part failed at byte {off}, trying again ({tries}/{}): {e:#}", ctx.settings.retries);
        pause(tries, ctx.cancel)?;
        // `{"nextExpectedRanges": ["12345-55232"]}`; unknown: this part again.
        let next = ctx.send(Request::get(session)).ok().filter(|r| r.is_success()).and_then(|r| r.json().ok());
        if let Some(at) = next.as_ref().and_then(|v| v["nextExpectedRanges"][0].as_str()?.split('-').next()?.parse::<u64>().ok()).filter(|at| *at <= size) {
            if at == size {
                // The last chunk arrived and only its answer got lost; ask for the item.
                if let Ok(done) = ctx.send(Request::get(session)).and_then(|r| r.error_for_status()).and_then(|r| r.json())
                    && done.get("id").is_some()
                {
                    (ctx.progress)(size, size);
                    return Ok(done);
                }
            } else {
                log::debug!("onedrive: it has {at} bytes, going on there");
                off = at;
            }
        }
    }
}

impl Uploader for OneDrive {
    fn id(&self) -> String {
        "onedrive".into()
    }
    fn name(&self) -> String {
        "OneDrive".into()
    }
    fn kinds(&self) -> Vec<DataKind> {
        ALL_FILES.to_vec()
    }
    fn category(&self) -> Category {
        Category::Cloud
    }
    fn help_url(&self) -> Option<&'static str> {
        Some("https://entra.microsoft.com/#view/Microsoft_AAD_RegisteredApps/ApplicationsListBlade")
    }
    fn oauth(&self) -> Option<Flow> {
        Some(Flow::OAuth2(&oauth::MICROSOFT))
    }
    fn fields(&self) -> Vec<SettingField> {
        with_fields(
            oauth::client_fields("Register an app in Microsoft Entra (App registrations → New registration, \"Personal Microsoft accounts\" or any), add the redirect URI under \"Mobile and desktop applications\", and copy the Application (client) ID.", false),
            vec![
                SettingField::new("path", "Folder", Text).default("Captare/%y-%mo"),
                SettingField::new("share", "Create an Anonymous View Link", Bool).default("true"),
            ],
        )
    }
    fn is_configured(&self, _o: &toml::Table, s: &Secrets) -> bool {
        signed_in("onedrive", s)
    }
    fn upload(&self, ctx: &UploadContext, data: &UploadData) -> Result<UploadResult> {
        let (token, updated) = oauth::bearer(ctx, "onedrive", &oauth::MICROSOFT)?;
        let auth = format!("Bearer {token}");
        let graph = ctx.api("https://graph.microsoft.com");
        let rel = object_key(&ctx.opt_explicit("path", "Captare/%y-%mo"), data.name());
        let enc = rel.split('/').map(pct).collect::<Vec<_>>().join("/");
        let size = data.len().unwrap_or(0);
        let item = if size <= 4 * 1024 * 1024 {
            let r = ctx.send(
                Request::put(format!("{graph}/v1.0/me/drive/root:/{enc}:/content?@microsoft.graph.conflictBehavior=rename"))
                    .header("Authorization", auth.clone())
                    .header("Content-Type", "application/octet-stream")
                    .body(data.as_body()),
            )?;
            if !r.is_success() {
                return Err(failed(r.status, format!("OneDrive upload failed (HTTP {}): {}", r.status, snippet(&r.body))));
            }
            r.json()?
        } else {
            let s = ctx.send(
                Request::post(format!("{graph}/v1.0/me/drive/root:/{enc}:/createUploadSession"))
                    .header("Authorization", auth.clone())
                    .json(&serde_json::json!({"item": {"@microsoft.graph.conflictBehavior": "rename"}})),
            )?;
            if !s.is_success() {
                return Err(failed(s.status, format!("OneDrive: no upload session (HTTP {}): {}", s.status, snippet(&s.body))));
            }
            let session = json_str(&s.json()?, &["uploadUrl"]).ok_or_else(|| anyhow!("OneDrive: no upload session: {}", snippet(&s.body)))?.to_string();
            // Chunks must be multiples of 320 KiB.
            const CHUNK: u64 = 320 * 1024 * 32;
            log::debug!("onedrive: sending {size} bytes in {} parts", size.div_ceil(CHUNK));
            onedrive_parts(ctx, &session, data, size, CHUNK)?
        };
        super::check_stored("OneDrive", Some(size), super::json_size(&item["size"]))?;
        let id = json_str(&item, &["id"]).ok_or_else(|| anyhow!("OneDrive returned no item id"))?.to_string();
        let url = json_str(&item, &["webUrl"]).map(str::to_string);
        // "shot 1.png" when the name was taken.
        let remote_name = json_str(&item, &["name"]).map(str::to_string);
        // Its path in the remote browser: the folder asked for, with the name it got.
        let folder = rel.rsplit_once('/').map(|(d, _)| d.to_string()).unwrap_or_default();
        let path = remote_name.as_deref().map(|n| if folder.is_empty() { n.to_string() } else { format!("{folder}/{n}") });
        let mut res = UploadResult { url, host: "OneDrive".into(), response: crate::truncate(&item.to_string(), 4096), updated_secrets: updated, remote_name, ..Default::default() };
        res.handle = handle([("path", path), ("item_id", Some(id.clone()))]);
        let share = || -> Result<(Option<String>, Option<String>)> {
            let r = ctx.send(
                Request::post(format!("{graph}/v1.0/me/drive/items/{}/createLink", pct(&id)))
                    .header("Authorization", auth)
                    .json(&serde_json::json!({"type": "view", "scope": "anonymous"})),
            )?;
            let v = r.error_for_status()?.json()?;
            Ok((v.pointer("/link/webUrl").and_then(|v| v.as_str()).map(str::to_string), json_str(&v, &["id"]).map(str::to_string)))
        };
        if ctx.opt_bool("share", true) {
            match share() {
                Ok((link, permission)) => {
                    if link.is_none() {
                        log::warn!("onedrive: no share link in the answer, the link only works for the account's owner");
                    }
                    res.url = link.or(res.url);
                    res.handle.extend(handle([("permission_id", permission)]));
                }
                Err(e) => res.warn("creating the share link failed", &e),
            }
        }
        Ok(res)
    }
    fn remote_actions(&self, r: &Remote) -> Vec<RemoteAction> {
        if r.get("item_id").is_some() && r.get("permission_id").is_some() { vec![RemoteAction::StopSharing] } else { vec![] }
    }
    fn remote_action(&self, ctx: &UploadContext, r: &Remote, _: RemoteAction) -> Result<Done> {
        let (token, _) = oauth::bearer(ctx, "onedrive", &oauth::MICROSOFT)?;
        let url = format!("{}/v1.0/me/drive/items/{}/permissions/{}", ctx.api("https://graph.microsoft.com"), pct(r.need("item_id")?), pct(r.need("permission_id")?));
        ok_or_gone("OneDrive", &ctx.send(Request::delete(url).header("Authorization", format!("Bearer {token}")))?, true)?;
        Ok(Done::Done)
    }
}

// ------------------------------------------------------------------------------ Google (shared)

/// Google's refusals; "too many requests" also comes as a 403.
fn google_failed(what: &str, r: &crate::http::Response) -> anyhow::Error {
    let busy = r.status == 403 && ["rateLimitExceeded", "userRateLimitExceeded", "RATE_LIMIT_EXCEEDED"].iter().any(|s| r.body.contains(s));
    failed(if busy { 429 } else { r.status }, format!("{what} (HTTP {}): {}", r.status, snippet(&r.body)))
}

/// Google resumable upload: POST metadata, then PUT the body to the session URL. After a
/// lost connection it goes on with what is missing.
fn google_resumable(ctx: &UploadContext, init_url: &str, auth: &str, meta: &serde_json::Value, data: &UploadData) -> Result<serde_json::Value> {
    let size = data.len().unwrap_or(0);
    let stamp = data.stamp()?;
    let r = ctx.send(
        Request::post(init_url)
            .header("Authorization", auth)
            .header("X-Upload-Content-Type", data.mime().to_string())
            .header("X-Upload-Content-Length", size.to_string())
            .json(meta),
    )?;
    if !r.is_success() {
        return Err(google_failed("upload session failed", &r));
    }
    let session = r.header("location").ok_or_else(|| anyhow!("no upload session URL"))?.to_string();
    log::debug!("google: upload session open, sending {size} bytes");
    let (mut off, mut tries) = (0, 0);
    loop {
        // Changed since the first part: the parts would not belong together.
        data.unchanged_since(stamp)?;
        let mut req = Request::put(session.clone()).header("Content-Type", data.mime().to_string());
        if off > 0 {
            req = req.header("Content-Range", format!("bytes {off}-{}/{size}", size - 1));
        }
        let progress = |sent: u64, _: u64| (ctx.progress)(off + sent, size);
        let mut e = match ctx.http()?.send(req.body(data.rest(off)?), &Monitor { progress: &progress, cancel: ctx.cancel }) {
            Ok(up) if up.is_success() => return up.json(),
            Ok(up) => google_failed("upload failed", &up),
            Err(e) => e,
        };
        // Where it stopped; asked until it answers.
        off = loop {
            if tries >= ctx.settings.retries || !crate::is_retryable(&e) {
                return Err(e);
            }
            tries += 1;
            log::warn!("google: the upload stopped, trying to go on ({tries}/{}): {e:#}", ctx.settings.retries);
            pause(tries, ctx.cancel)?;
            match ctx.send(Request::put(session.clone()).header("Content-Range", format!("bytes */{size}")).body(Body::Bytes(Vec::new()))) {
                // All of it had arrived; only the answer got lost.
                Ok(r) if r.is_success() => return r.json(),
                // `Range: bytes=0-42`: the first 43 bytes are there (no Range: none).
                Ok(r) if r.status == 308 => match r.header("range") {
                    None => break 0,
                    Some(v) => match v.trim().strip_prefix("bytes=0-").and_then(|n| n.parse::<u64>().ok()) {
                        Some(n) if n.checked_add(1).is_some_and(|next| next < size) => break n + 1,
                        _ => return Err(e),
                    },
                },
                Ok(r) => e = google_failed("upload failed", &r),
                Err(next) => e = next,
            }
        };
        log::debug!("google: it has {off} bytes, going on there");
    }
}

// ------------------------------------------------------------------------------ Google Drive

pub struct GoogleDrive;

const GOOGLE_HELP: &str = "Google Cloud Console → APIs & Services: enable the API, configure the OAuth consent screen, then Credentials → Create credentials → OAuth client ID → \"Desktop app\" (loopback redirects are allowed automatically). https://console.cloud.google.com/apis/credentials";

impl Uploader for GoogleDrive {
    fn id(&self) -> String {
        "google_drive".into()
    }
    fn name(&self) -> String {
        "Google Drive".into()
    }
    fn kinds(&self) -> Vec<DataKind> {
        ALL_FILES.to_vec()
    }
    fn category(&self) -> Category {
        Category::Cloud
    }
    fn help_url(&self) -> Option<&'static str> {
        Some("https://console.cloud.google.com/apis/credentials")
    }
    fn oauth(&self) -> Option<Flow> {
        Some(Flow::OAuth2(&oauth::GOOGLE_DRIVE))
    }
    fn fields(&self) -> Vec<SettingField> {
        with_fields(
            oauth::client_fields(GOOGLE_HELP, true),
            vec![
                SettingField::new("folder_id", "Folder ID (optional)", Text).help("The ID at the end of the folder's URL. Empty = My Drive root."),
                SettingField::new("public", "Anyone with the Link Can View", Bool).default("true"),
                SettingField::new("direct", "Direct Download Link", Bool).default("false"),
            ],
        )
    }
    fn is_configured(&self, _o: &toml::Table, s: &Secrets) -> bool {
        signed_in("google_drive", s)
    }
    fn upload(&self, ctx: &UploadContext, data: &UploadData) -> Result<UploadResult> {
        let (token, updated) = oauth::bearer(ctx, "google_drive", &oauth::GOOGLE_DRIVE)?;
        let auth = format!("Bearer {token}");
        let api = ctx.api("https://www.googleapis.com");
        let mut meta = serde_json::json!({"name": data.name(), "mimeType": data.mime()});
        let folder = ctx.opt("folder_id");
        if !folder.trim().is_empty() {
            meta["parents"] = serde_json::json!([folder.trim()]);
        }
        let file = google_resumable(
            ctx,
            &format!("{api}/upload/drive/v3/files?uploadType=resumable&supportsAllDrives=true&fields=id,size,md5Checksum,webViewLink,webContentLink"),
            &auth,
            &meta,
            data,
        )
        .context("Google Drive")?;
        super::check_stored("Google Drive", data.len(), super::json_size(&file["size"]))?;
        check_hash("Google Drive", super::json_hash(&file["md5Checksum"]), || data.hash::<md5::Md5>())?;
        let id = json_str(&file, &["id"]).ok_or_else(|| anyhow!("Google Drive returned no file id"))?.to_string();
        log::debug!("google_drive: stored {}, making it public: {}", if folder.trim().is_empty() { "in My Drive" } else { "in the configured folder" }, ctx.opt_bool("public", true));
        let shared = if ctx.opt_bool("public", true) {
            ctx.send(
                Request::post(format!("{api}/drive/v3/files/{}/permissions?supportsAllDrives=true", pct(&id)))
                    .header("Authorization", auth)
                    .json(&serde_json::json!({"role": "reader", "type": "anyone"})),
            )
            .and_then(|r| r.error_for_status().map(|_| ()))
        } else {
            Ok(())
        };
        let url = if ctx.opt_bool("direct", false) {
            format!("https://drive.google.com/uc?export=download&id={}", pct(&id))
        } else {
            json_str(&file, &["webViewLink"]).map(str::to_string).unwrap_or_else(|| format!("https://drive.google.com/file/d/{}/view", pct(&id)))
        };
        let mut r = UploadResult::with_url("Google Drive", url, &file.to_string());
        // The remote browser finds Drive files by their id.
        r.handle = handle([("path", Some(id.clone())), ("public", (ctx.opt_bool("public", true) && shared.is_ok()).then(|| "1".to_string()))]);
        if let Err(e) = shared {
            r.warn("making the file public failed", &e);
        }
        r.updated_secrets = updated;
        Ok(r)
    }
    fn remote_actions(&self, r: &Remote) -> Vec<RemoteAction> {
        if r.get("public").is_some() && r.get("path").is_some() { vec![RemoteAction::StopSharing] } else { vec![] }
    }
    fn remote_action(&self, ctx: &UploadContext, r: &Remote, _: RemoteAction) -> Result<Done> {
        let (token, _) = oauth::bearer(ctx, "google_drive", &oauth::GOOGLE_DRIVE)?;
        // "Anyone with the link" has this fixed permission id.
        let url = format!("{}/drive/v3/files/{}/permissions/anyoneWithLink?supportsAllDrives=true", ctx.api("https://www.googleapis.com"), pct(r.need("path")?));
        ok_or_gone("Google Drive", &ctx.send(Request::delete(url).header("Authorization", format!("Bearer {token}")))?, true)?;
        Ok(Done::Done)
    }
}

// ------------------------------------------------------------------------------ YouTube

pub struct YouTube;

impl Uploader for YouTube {
    fn id(&self) -> String {
        "youtube".into()
    }
    fn name(&self) -> String {
        "YouTube".into()
    }
    fn kinds(&self) -> Vec<DataKind> {
        vec![DataKind::File]
    }
    fn category(&self) -> Category {
        Category::Cloud
    }
    fn help_url(&self) -> Option<&'static str> {
        Some("https://console.cloud.google.com/apis/library/youtube.googleapis.com")
    }
    fn oauth(&self) -> Option<Flow> {
        Some(Flow::OAuth2(&oauth::GOOGLE_YOUTUBE))
    }
    fn fields(&self) -> Vec<SettingField> {
        with_fields(
            oauth::client_fields(GOOGLE_HELP, true),
            vec![
                SettingField::new("privacy", "Privacy", Choice(vec!["private".into(), "unlisted".into(), "public".into()])).default("unlisted"),
                SettingField::new("short_link", "Use youtu.be Short Link", Bool).default("true"),
            ],
        )
    }
    fn is_configured(&self, _o: &toml::Table, s: &Secrets) -> bool {
        signed_in("youtube", s)
    }
    fn upload(&self, ctx: &UploadContext, data: &UploadData) -> Result<UploadResult> {
        if !data.mime().starts_with("video/") && data.mime() != "image/gif" {
            bail!("YouTube only accepts videos");
        }
        let (token, updated) = oauth::bearer(ctx, "youtube", &oauth::GOOGLE_YOUTUBE)?;
        let api = ctx.api("https://www.googleapis.com");
        let title = std::path::Path::new(data.name()).file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
        let privacy = ctx.opt_or("privacy", "unlisted");
        if !matches!(privacy.as_str(), "private" | "unlisted" | "public") {
            bail!("invalid YouTube privacy {privacy:?}");
        }
        let meta = serde_json::json!({
            "snippet": {"title": title.chars().take(100).collect::<String>(), "description": "Uploaded with Captare", "categoryId": "22"},
            "status": {"privacyStatus": privacy},
        });
        let v = google_resumable(ctx, &format!("{api}/upload/youtube/v3/videos?uploadType=resumable&part=snippet,status"), &format!("Bearer {token}"), &meta, data)
            .context("YouTube")?;
        let id = json_str(&v, &["id"]).ok_or_else(|| anyhow!("YouTube returned no video id"))?;
        let url = if ctx.opt_bool("short_link", true) { format!("https://youtu.be/{}", pct(id)) } else { format!("https://www.youtube.com/watch?v={}", pct(id)) };
        let mut r = UploadResult::with_url("YouTube", url, &v.to_string());
        r.handle = handle([("video_id", Some(id.to_string()))]);
        r.thumbnail_url = Some(format!("https://i.ytimg.com/vi/{}/hqdefault.jpg", pct(id)));
        r.updated_secrets = updated;
        Ok(r)
    }
    fn remote_actions(&self, r: &Remote) -> Vec<RemoteAction> {
        if r.get("video_id").is_some() { vec![RemoteAction::Delete] } else { vec![] }
    }
    fn remote_action(&self, ctx: &UploadContext, r: &Remote, _: RemoteAction) -> Result<Done> {
        let (token, _) = oauth::bearer(ctx, "youtube", &oauth::GOOGLE_YOUTUBE)?;
        let url = format!("{}/youtube/v3/videos?id={}", ctx.api("https://www.googleapis.com"), pct(r.need("video_id")?));
        let resp = ctx.send(Request::delete(url).header("Authorization", format!("Bearer {token}")))?;
        // Sign-ins from before deleting was possible may upload only.
        if resp.status == 403 && resp.body.contains("insufficient") {
            bail!("YouTube: sign in again in YouTube's settings to allow Captare to delete videos");
        }
        ok_or_gone("YouTube", &resp, true)?;
        Ok(Done::Done)
    }
}

// ------------------------------------------------------------------------------ Google Cloud Storage

pub struct GoogleCloudStorage;

impl Uploader for GoogleCloudStorage {
    fn id(&self) -> String {
        "gcs".into()
    }
    fn name(&self) -> String {
        "Google Cloud Storage".into()
    }
    fn kinds(&self) -> Vec<DataKind> {
        ALL_FILES.to_vec()
    }
    fn category(&self) -> Category {
        Category::Storage
    }
    fn help_url(&self) -> Option<&'static str> {
        Some("https://console.cloud.google.com/storage/browser")
    }
    fn oauth(&self) -> Option<Flow> {
        Some(Flow::OAuth2(&oauth::GOOGLE_STORAGE))
    }
    fn fields(&self) -> Vec<SettingField> {
        with_fields(
            oauth::client_fields(GOOGLE_HELP, true),
            vec![
                SettingField::new("bucket", "Bucket", Text),
                SettingField::new("path", "Object Path", Text).default("%y/%mo"),
                SettingField::new("public", "Make Object Public (predefinedAcl=publicRead)", Bool).default("false"),
                SettingField::new("public_url", "Custom Domain (optional)", Text).help("e.g. https://cdn.example.com"),
            ],
        )
    }
    fn is_configured(&self, o: &toml::Table, s: &Secrets) -> bool {
        signed_in("gcs", s) && !crate::option_str(o, "bucket").trim().is_empty()
    }
    fn upload(&self, ctx: &UploadContext, data: &UploadData) -> Result<UploadResult> {
        let (token, updated) = oauth::bearer(ctx, "gcs", &oauth::GOOGLE_STORAGE)?;
        let bucket = ctx.opt("bucket");
        if !bucket.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.')) || bucket.is_empty() {
            bail!("invalid bucket name");
        }
        let key = object_key(&ctx.opt_explicit("path", "%y/%mo"), data.name());
        let api = ctx.api("https://storage.googleapis.com");
        let mut u = format!("{api}/upload/storage/v1/b/{}/o?uploadType=media&name={}", pct(&bucket), pct(&key));
        if ctx.opt_bool("public", false) {
            u.push_str("&predefinedAcl=publicRead");
        }
        let r = ctx.send(
            Request::new(Method::POST, u)
                .header("Authorization", format!("Bearer {token}"))
                .header("Content-Type", data.mime().to_string())
                .body(data.as_body()),
        )?;
        if !r.is_success() {
            return Err(google_failed("Google Cloud Storage upload failed", &r));
        }
        let stored = r.json().unwrap_or_default();
        super::check_stored("Google Cloud Storage", data.len(), super::json_size(&stored["size"]))?;
        check_hash("Google Cloud Storage", super::json_hash(&stored["md5Hash"]), || data.hash::<md5::Md5>())?;
        let enc = key.split('/').map(pct).collect::<Vec<_>>().join("/");
        let custom = ctx.opt("public_url");
        let url = if custom.trim().is_empty() { format!("https://storage.googleapis.com/{bucket}/{enc}") } else { format!("{}/{enc}", super::base(&custom)) };
        let mut res = UploadResult::with_url("Google Cloud Storage", url, &r.body);
        res.handle = handle([("path", Some(key.clone()))]);
        res.updated_secrets = updated;
        Ok(res)
    }
}

// ------------------------------------------------------------------------------ Box

pub struct BoxCom;

impl Uploader for BoxCom {
    fn id(&self) -> String {
        "box".into()
    }
    fn name(&self) -> String {
        "Box".into()
    }
    fn kinds(&self) -> Vec<DataKind> {
        ALL_FILES.to_vec()
    }
    fn category(&self) -> Category {
        Category::Cloud
    }
    fn help_url(&self) -> Option<&'static str> {
        Some("https://app.box.com/developers/console")
    }
    fn oauth(&self) -> Option<Flow> {
        Some(Flow::OAuth2(&oauth::BOX))
    }
    fn fields(&self) -> Vec<SettingField> {
        with_fields(
            oauth::client_fields("Box Developer Console → Create Platform App → Custom App → User Authentication (OAuth 2.0); add the redirect URI and copy the client ID and secret.", true),
            vec![
                SettingField::new("folder_id", "Folder ID", Text).default("0").help("0 = All Files"),
                SettingField::new("share", "Create an Open Shared Link", Bool).default("true"),
                SettingField::new("direct", "Direct Download Link", Bool).default("false"),
            ],
        )
    }
    fn is_configured(&self, _o: &toml::Table, s: &Secrets) -> bool {
        signed_in("box", s)
    }
    fn upload(&self, ctx: &UploadContext, data: &UploadData) -> Result<UploadResult> {
        let (token, updated) = oauth::bearer(ctx, "box", &oauth::BOX)?;
        let auth = format!("Bearer {token}");
        let folder = ctx.opt_or("folder_id", "0");
        if !folder.chars().all(|c| c.is_ascii_digit()) {
            bail!("Box folder ID must be numeric");
        }
        let attrs = serde_json::json!({"name": data.name(), "parent": {"id": folder}}).to_string();
        let m = crate::multipart::Multipart::new().text("attributes", &attrs).data("file", data);
        let up = ctx.api("https://upload.box.com");
        let r = ctx.send(Request::post(format!("{up}/api/2.0/files/content")).header("Authorization", auth.clone()).multipart(m))?;
        if !r.is_success() {
            return Err(failed(r.status, format!("Box upload failed (HTTP {}): {}", r.status, snippet(&r.body))));
        }
        let v = r.json()?;
        super::check_stored("Box", data.len(), super::json_size(&v["entries"][0]["size"]))?;
        check_hash("Box", super::json_hash(&v["entries"][0]["sha1"]), || data.hash::<sha1::Sha1>())?;
        let id = v.pointer("/entries/0/id").and_then(|x| x.as_str()).ok_or_else(|| anyhow!("Box returned no file id"))?.to_string();
        let url = Some(format!("https://app.box.com/file/{id}"));
        let mut res = UploadResult { url, host: "Box".into(), response: crate::truncate(&v.to_string(), 4096), updated_secrets: updated, ..Default::default() };
        res.handle = handle([("file_id", Some(id.clone()))]);
        let share = || -> Result<Option<String>> {
            let api = ctx.api("https://api.box.com");
            let s = ctx.send(
                Request::put(format!("{api}/2.0/files/{id}?fields=shared_link"))
                    .header("Authorization", auth)
                    .json(&serde_json::json!({"shared_link": {"access": "open"}})),
            )?;
            let sv = s.error_for_status()?.json()?;
            let key = if ctx.opt_bool("direct", false) { "/shared_link/download_url" } else { "/shared_link/url" };
            Ok(sv.pointer(key).and_then(|x| x.as_str()).map(str::to_string))
        };
        if ctx.opt_bool("share", true) {
            match share() {
                Ok(link) => {
                    if link.is_none() {
                        log::warn!("box: no share link in the answer, the link only works for the account's owner");
                    }
                    res.url = link.or(res.url)
                }
                Err(e) => res.warn("creating the share link failed", &e),
            }
        }
        if ctx.opt_bool("share", true) && res.url.as_deref().is_some_and(|u| !u.starts_with("https://app.box.com/file/")) {
            res.handle.extend(handle([("shared", Some("1".into()))]));
        }
        Ok(res)
    }
    fn remote_actions(&self, r: &Remote) -> Vec<RemoteAction> {
        let mut v = vec![];
        if r.get("file_id").is_some() {
            v.push(RemoteAction::Delete);
            if r.get("shared").is_some() {
                v.push(RemoteAction::StopSharing);
            }
        }
        v
    }
    fn remote_action(&self, ctx: &UploadContext, r: &Remote, a: RemoteAction) -> Result<Done> {
        let (token, _) = oauth::bearer(ctx, "box", &oauth::BOX)?;
        let id = r.need("file_id")?;
        if !id.chars().all(|c| c.is_ascii_digit()) {
            bail!("invalid Box file id");
        }
        let api = ctx.api("https://api.box.com");
        let req = match a {
            // To the Box trash, where it can be restored.
            RemoteAction::Delete => Request::delete(format!("{api}/2.0/files/{id}")),
            _ => Request::put(format!("{api}/2.0/files/{id}?fields=shared_link")).json(&serde_json::json!({"shared_link": null})),
        };
        ok_or_gone("Box", &ctx.send(req.header("Authorization", format!("Bearer {token}")))?, true)?;
        Ok(Done::Done)
    }
}

/// Shared by provider-agnostic helpers in tests.
#[allow(dead_code)]
pub(crate) fn provider_for(id: &str) -> Option<&'static Provider> {
    match id {
        "dropbox" => Some(&oauth::DROPBOX),
        "onedrive" => Some(&oauth::MICROSOFT),
        "google_drive" => Some(&oauth::GOOGLE_DRIVE),
        "youtube" => Some(&oauth::GOOGLE_YOUTUBE),
        "gcs" => Some(&oauth::GOOGLE_STORAGE),
        "box" => Some(&oauth::BOX),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mock::{serve, Env, Reply};
    use std::sync::Arc;

    fn env_for(id: &str, base: &str) -> Env {
        let mut env = Env::new();
        env.options.insert("api_base".into(), base.into());
        env.secrets.set(format!("{id}.client_id"), "cid");
        env.secrets.set(format!("{id}.access_token"), "TOKEN");
        env
    }

    fn bytes(name: &str, mime: &str) -> UploadData {
        UploadData::Bytes { data: Arc::new(b"DATA".to_vec()), name: name.into(), mime: mime.into() }
    }

    #[test]
    fn dropbox_upload_and_share() {
        let (base, rx) = serve(2, |r| {
            if r.path.ends_with("/files/upload") {
                Reply::ok(r#"{"path_display":"/Captare/x/é.png"}"#)
            } else {
                Reply::ok(r#"{"url":"https://www.dropbox.com/s/abc/x.png?dl=0"}"#)
            }
        });
        let mut env = env_for("dropbox", &base);
        env.options.insert("direct".into(), true.into());
        let r = Dropbox.upload(&env.ctx(), &bytes("é.png", "image/png")).unwrap();
        assert_eq!(r.url.as_deref(), Some("https://www.dropbox.com/s/abc/x.png?raw=1"));
        let up = rx.recv().unwrap();
        assert_eq!(up.header("authorization"), Some("Bearer TOKEN"));
        let arg = up.header("dropbox-api-arg").unwrap();
        assert!(arg.is_ascii() && arg.contains("\\u00e9"), "{arg}");
        assert_eq!(up.body, b"DATA");
        let share = rx.recv().unwrap();
        assert!(String::from_utf8_lossy(&share.body).contains("\"public\""));
    }

    #[test]
    fn token_refresh_is_returned() {
        let (base, rx) = serve(2, |r| {
            if r.path == "/token" {
                Reply::ok(r#"{"access_token":"NEW","expires_in":3600}"#)
            } else {
                Reply::ok(r#"{"id":"F1","webViewLink":"https://drive.google.com/file/d/F1/view"}"#)
            }
        });
        let mut env = env_for("google_drive", &base);
        env.secrets.set("google_drive.expires_at", "1");
        env.secrets.set("google_drive.refresh_token", "RT");
        env.options.insert("public".into(), false.into());
        // Resumable: init returns the session in Location; the mock answers the PUT too.
        let (base2, _rx2) = serve(1, |_| Reply::ok(r#"{"id":"F1","webViewLink":"https://drive.google.com/file/d/F1/view"}"#));
        let (init, _rx3) = serve(1, move |_| Reply { status: 200, headers: vec![("Location".into(), format!("{base2}/session"))], body: String::new() });
        // Route: token → `base`, init → `init`.
        env.options.insert("api_base".into(), base.clone().into());
        let token = oauth::bearer(&env.ctx(), "google_drive", &oauth::GOOGLE_DRIVE).unwrap();
        assert_eq!(token.0, "NEW");
        assert!(token.1.iter().any(|(k, v)| k == "google_drive.access_token" && v == "NEW"));
        assert!(token.1.iter().any(|(k, v)| k == "google_drive.refresh_token" && v == "RT"));
        let req = rx.recv().unwrap();
        assert!(String::from_utf8_lossy(&req.body).contains("grant_type=refresh_token"));
        // Now the upload itself through the resumable session.
        env.secrets.set("google_drive.expires_at", "0");
        env.secrets.set("google_drive.access_token", "NEW");
        env.options.insert("api_base".into(), init.into());
        let r = GoogleDrive.upload(&env.ctx(), &bytes("a.png", "image/png")).unwrap();
        assert_eq!(r.url.as_deref(), Some("https://drive.google.com/file/d/F1/view"));
    }

    #[test]
    fn box_attributes_first() {
        let (base, rx) = serve(1, |_| Reply::ok(r#"{"entries":[{"id":"42"}]}"#));
        let mut env = env_for("box", &base);
        env.options.insert("share".into(), false.into());
        let r = BoxCom.upload(&env.ctx(), &bytes("a.txt", "text/plain")).unwrap();
        assert_eq!(r.url.as_deref(), Some("https://app.box.com/file/42"));
        let req = rx.recv().unwrap();
        let ct = req.header("content-type").unwrap();
        let parts = crate::multipart::parse(&req.body, ct.split("boundary=").nth(1).unwrap());
        assert_eq!(parts[0].0, "attributes");
        assert_eq!(parts[1].0, "file");
    }

    #[test]
    fn not_signed_in() {
        let env = Env::new();
        assert!(!Dropbox.is_configured(&env.options, &env.secrets));
        assert!(Dropbox.upload(&env.ctx(), &bytes("a.png", "image/png")).is_err());
    }
}
