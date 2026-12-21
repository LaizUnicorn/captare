//! Object storage and self-hosted services: Azure Blob Storage, Backblaze B2 (native
//! API), Seafile, Immich, Plik, Chevereto.

use anyhow::{anyhow, bail, Context, Result};
use base64::Engine;
use captare_core::config::Secrets;
use captare_core::logs::hide_values;
use hmac::{Hmac, Mac};
use sha2::Sha256;

use super::storage::{encode_key, object_key};
use super::{base, json_str, need};
use crate::http::{pct, snippet, Request};
use crate::multipart::Multipart;
use crate::FieldKind::*;
use crate::remote::{handle, ok_or_gone, Done, Remote, RemoteAction};
use crate::{has_fields, Category, DataKind, SettingField, UploadContext, UploadData, UploadResult, Uploader};

const ALL_FILES: &[DataKind] = &[DataKind::Image, DataKind::File, DataKind::Text];

fn b64() -> base64::engine::GeneralPurpose {
    base64::engine::general_purpose::STANDARD
}

// ------------------------------------------------------------------------------ Azure

pub struct Azure;

/// Shared Key signature for a Put Blob request (API version 2021-08-06).
pub(crate) fn azure_shared_key(account: &str, key_b64: &str, content_length: u64, content_type: &str, ms_headers: &[(&str, &str)], resource: &str) -> Result<String> {
    let mut hs: Vec<(String, String)> = ms_headers.iter().map(|(k, v)| (k.to_ascii_lowercase(), v.trim().to_string())).collect();
    hs.sort();
    let canon_headers: String = hs.iter().map(|(k, v)| format!("{k}:{v}\n")).collect();
    let len = if content_length == 0 { String::new() } else { content_length.to_string() };
    let sts = format!("PUT\n\n\n{len}\n\n{content_type}\n\n\n\n\n\n\n{canon_headers}/{account}{resource}");
    let key = b64().decode(key_b64.trim()).context("Azure account key is not valid base64")?;
    let mut mac = Hmac::<Sha256>::new_from_slice(&key).map_err(|_| anyhow!("invalid key"))?;
    mac.update(sts.as_bytes());
    Ok(format!("SharedKey {account}:{}", b64().encode(mac.finalize().into_bytes())))
}

impl Uploader for Azure {
    fn id(&self) -> String {
        "azure".into()
    }
    fn name(&self) -> String {
        "Azure Blob Storage".into()
    }
    fn kinds(&self) -> Vec<DataKind> {
        ALL_FILES.to_vec()
    }
    fn category(&self) -> Category {
        Category::Storage
    }
    fn help_url(&self) -> Option<&'static str> {
        Some("https://portal.azure.com/#browse/Microsoft.Storage%2FStorageAccounts")
    }
    fn fields(&self) -> Vec<SettingField> {
        vec![
            SettingField::new("account", "Storage Account", Text),
            SettingField::new("container", "Container", Text),
            SettingField::new("access_key", "Account Key (Shared Key)", Secret).help("Either an account key …"),
            SettingField::new("sas", "SAS Token", Secret).help("… or a SAS token with create/write permission (starts with sv=…)."),
            SettingField::new("path", "Blob Path", Text).default("%y/%mo"),
            SettingField::new("public_url", "Custom Domain (optional)", Text).help("e.g. https://cdn.example.com"),
        ]
    }
    fn is_configured(&self, o: &toml::Table, s: &Secrets) -> bool {
        has_fields("azure", o, s, &[], &["account", "container"]) && (s.get("azure.access_key").is_some() || s.get("azure.sas").is_some())
    }
    fn upload(&self, ctx: &UploadContext, data: &UploadData) -> Result<UploadResult> {
        let account = ctx.opt("account");
        let container = ctx.opt("container");
        if !account.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit()) || account.is_empty() {
            bail!("invalid Azure storage account name");
        }
        if !container.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-') || container.is_empty() {
            bail!("invalid Azure container name");
        }
        let key = object_key(&ctx.opt_explicit("path", "%y/%mo"), data.name());
        let blob = encode_key(&key);
        let host = ctx.api(&format!("https://{account}.blob.core.windows.net"));
        let resource = format!("/{container}/{blob}");
        let date = chrono::Utc::now().format("%a, %d %b %Y %H:%M:%S GMT").to_string();
        let mime = data.mime().to_string();
        let ms = [("x-ms-blob-type", "BlockBlob"), ("x-ms-date", date.as_str()), ("x-ms-version", "2021-08-06")];
        let mut req_url = format!("{host}{resource}");
        let mut req = Request::put(req_url.clone()).header("Content-Type", mime.clone());
        for (k, v) in ms {
            req = req.header(k, v);
        }
        log::debug!("azure: storing {blob} in container {container}, signed with the {}", if ctx.secret("azure", "sas").is_some() { "SAS token" } else { "account key" });
        if let Some(sas) = ctx.secret("azure", "sas") {
            req_url = format!("{req_url}?{}", sas.trim_start_matches('?'));
            req.url = req_url;
        } else {
            let key = need(ctx.secret("azure", "access_key"), "Azure account key")?;
            let auth = azure_shared_key(&account, key, data.len().unwrap_or(0), &mime, &ms, &resource)?;
            req = req.header("Authorization", auth);
        }
        let r = ctx.send(req.body(data.as_body()))?;
        if !r.is_success() {
            let msg = crate::syntax::xml_path(&r.body, "//Message").unwrap_or_else(|_| snippet(&r.body));
            bail!("Azure upload failed (HTTP {}): {msg}", r.status);
        }
        let custom = ctx.opt("public_url");
        let url = if custom.trim().is_empty() { format!("https://{account}.blob.core.windows.net{resource}") } else { format!("{}/{blob}", base(&custom)) };
        let mut res = UploadResult::with_url("Azure", url, &r.body);
        res.handle = handle([("path", Some(key))]);
        Ok(res)
    }
}

// ------------------------------------------------------------------------------ Backblaze B2

pub struct BackblazeB2;

/// The id of the only bucket the key is good for (`None`: all of them), from the answer to
/// the sign-in. It must be the one in the settings, whose name the links are made with.
pub(crate) fn b2_key_bucket(auth: &serde_json::Value, bucket: &str) -> Result<Option<String>> {
    if let Some(only) = json_str(auth, &["allowed", "bucketName"])
        && !only.eq_ignore_ascii_case(bucket.trim())
    {
        bail!("B2: this application key is only for the bucket {only:?}, not {bucket:?}");
    }
    Ok(json_str(auth, &["allowed", "bucketId"]).map(str::to_string))
}

fn sha1_of(data: &UploadData) -> Result<String> {
    use sha1::Digest;
    use std::io::Read;
    let mut h = sha1::Sha1::new();
    match data {
        UploadData::File { path, .. } => {
            let mut f = std::fs::File::open(path)?;
            let mut buf = vec![0u8; 64 * 1024];
            loop {
                let n = f.read(&mut buf)?;
                if n == 0 {
                    break;
                }
                h.update(&buf[..n]);
            }
        }
        UploadData::Bytes { data, .. } => h.update(data.as_slice()),
        UploadData::Text { text, .. } => h.update(text.as_bytes()),
        UploadData::Url(_) => bail!("cannot store a URL"),
    }
    Ok(hex::encode(h.finalize()))
}

impl Uploader for BackblazeB2 {
    fn id(&self) -> String {
        "b2".into()
    }
    fn name(&self) -> String {
        "Backblaze B2".into()
    }
    fn kinds(&self) -> Vec<DataKind> {
        ALL_FILES.to_vec()
    }
    fn category(&self) -> Category {
        Category::Storage
    }
    fn help_url(&self) -> Option<&'static str> {
        Some("https://secure.backblaze.com/app_keys.htm")
    }
    fn fields(&self) -> Vec<SettingField> {
        vec![
            SettingField::new("key_id", "Application Key ID", Secret),
            SettingField::new("app_key", "Application Key", Secret),
            SettingField::new("bucket", "Bucket Name", Text),
            SettingField::new("path", "File Path", Text).default("%y/%mo"),
            SettingField::new("public_url", "Custom Domain (optional)", Text).help("e.g. https://cdn.example.com/file/<bucket>"),
        ]
    }
    fn is_configured(&self, o: &toml::Table, s: &Secrets) -> bool {
        has_fields("b2", o, s, &["key_id", "app_key"], &["bucket"])
    }
    fn upload(&self, ctx: &UploadContext, data: &UploadData) -> Result<UploadResult> {
        let basic = format!("Basic {}", b64().encode(format!("{}:{}", need(ctx.secret("b2", "key_id"), "key ID")?, need(ctx.secret("b2", "app_key"), "application key")?)));
        let bucket = ctx.opt("bucket");
        let api = ctx.api("https://api.backblazeb2.com");
        let a = ctx.send(Request::get(format!("{api}/b2api/v2/b2_authorize_account")).header("Authorization", basic))?;
        if !a.is_success() {
            bail!("B2 authorization failed (HTTP {}): {}", a.status, snippet(&a.body));
        }
        let av = a.json()?;
        let token = json_str(&av, &["authorizationToken"]).ok_or_else(|| anyhow!("B2: no token"))?.to_string();
        hide_values([token.as_str()]);
        let api_url = json_str(&av, &["apiUrl"]).ok_or_else(|| anyhow!("B2: no apiUrl"))?.to_string();
        let download_url = json_str(&av, &["downloadUrl"]).unwrap_or_default().to_string();
        let account = json_str(&av, &["accountId"]).unwrap_or_default().to_string();
        let bucket_id = match b2_key_bucket(&av, &bucket)? {
            Some(id) => id,
            None => {
                log::debug!("b2: the key is good for all buckets, looking up {bucket}");
                let l = ctx.send(
                    Request::post(format!("{api_url}/b2api/v2/b2_list_buckets"))
                        .header("Authorization", token.clone())
                        .json(&serde_json::json!({"accountId": account, "bucketName": bucket})),
                )?;
                l.json()?.pointer("/buckets/0/bucketId").and_then(|v| v.as_str()).ok_or_else(|| anyhow!("B2 bucket {bucket:?} not found"))?.to_string()
            }
        };
        let u = ctx.send(
            Request::post(format!("{api_url}/b2api/v2/b2_get_upload_url"))
                .header("Authorization", token)
                .json(&serde_json::json!({"bucketId": bucket_id})),
        )?;
        let uv = u.json()?;
        let upload_url = json_str(&uv, &["uploadUrl"]).ok_or_else(|| anyhow!("B2: no upload URL: {}", snippet(&u.body)))?.to_string();
        let up_token = json_str(&uv, &["authorizationToken"]).unwrap_or_default().to_string();
        hide_values([up_token.as_str()]);
        let name = object_key(&ctx.opt_explicit("path", "%y/%mo"), data.name());
        log::debug!("b2: storing {name} in bucket {bucket}");
        let enc = encode_key(&name);
        let r = ctx.send(
            Request::post(upload_url)
                .header("Authorization", up_token)
                .header("X-Bz-File-Name", enc.clone())
                .header("Content-Type", data.mime().to_string())
                .header("X-Bz-Content-Sha1", sha1_of(data)?)
                .body(data.as_body()),
        )?;
        if !r.is_success() {
            bail!("B2 upload failed (HTTP {}): {}", r.status, snippet(&r.body));
        }
        let custom = ctx.opt("public_url");
        let url = if custom.trim().is_empty() { format!("{download_url}/file/{}/{enc}", pct(&bucket)) } else { format!("{}/{enc}", base(&custom)) };
        let mut res = UploadResult::with_url("Backblaze B2", url, &r.body);
        res.handle = handle([("path", Some(name.clone()))]);
        Ok(res)
    }
}

// ------------------------------------------------------------------------------ Seafile

pub struct Seafile;

impl Uploader for Seafile {
    fn id(&self) -> String {
        "seafile".into()
    }
    fn name(&self) -> String {
        "Seafile".into()
    }
    fn kinds(&self) -> Vec<DataKind> {
        ALL_FILES.to_vec()
    }
    fn category(&self) -> Category {
        Category::SelfHosted
    }
    fn fields(&self) -> Vec<SettingField> {
        vec![
            SettingField::new("url", "Server URL", Text).help("e.g. https://seafile.example.com"),
            SettingField::new("token", "API Token", Secret).help("Or leave empty and fill username + password to obtain one."),
            SettingField::new("username", "Username / Email", Text),
            SettingField::new("password", "Password", Secret),
            SettingField::new("repo_id", "Library ID", Text).help("The UUID in the library's URL"),
            SettingField::new("path", "Folder", Text).default("/Captare"),
            SettingField::new("share", "Create a Share Link", Bool).default("true"),
        ]
    }
    fn is_configured(&self, o: &toml::Table, s: &Secrets) -> bool {
        has_fields("seafile", o, s, &[], &["url", "repo_id"]) && (s.get("seafile.token").is_some() || s.get("seafile.password").is_some())
    }
    fn upload(&self, ctx: &UploadContext, data: &UploadData) -> Result<UploadResult> {
        let server = base(&ctx.opt("url"));
        let mut updated = vec![];
        let (user, pass) = (ctx.opt("username"), ctx.secret("seafile", "password").unwrap_or_default());
        let who = [server.as_str(), user.as_str(), pass];
        let can_login = !user.trim().is_empty() && !pass.is_empty();
        let mut login = || -> Result<String> {
            let pass = need(Some(pass), "Seafile password")?;
            let r = ctx.send(Request::post(format!("{server}/api2/auth-token/")).form(&[("username", user.as_str()), ("password", pass)]))?;
            let t = json_str(&r.json()?, &["token"]).ok_or_else(|| anyhow!("Seafile login failed: {}", snippet(&r.body)))?.to_string();
            hide_values([t.as_str()]);
            log::debug!("seafile: signed in as {user}");
            updated.push(("seafile.token".to_string(), t.clone()));
            updated.push(("seafile.login".to_string(), super::login_mark(&t, &who)));
            Ok(format!("Token {t}"))
        };
        // A token from a login that was changed since is not used any more.
        let cached = ctx.secret("seafile", "token").filter(|t| !(can_login && super::from_other_login(ctx.secret("seafile", "login"), t, &who)));
        log::debug!("seafile: {}", if cached.is_some() { "using the remembered token" } else { "no token for this login, signing in" });
        let mut auth = match cached {
            Some(t) => format!("Token {t}"),
            None => login()?,
        };
        let repo = ctx.opt("repo_id");
        if !repo.chars().all(|c| c.is_ascii_hexdigit() || c == '-') || repo.is_empty() {
            bail!("invalid Seafile library ID");
        }
        let dir = format!("/{}", super::ftp::remote_segments(&ctx.opt_explicit("path", "/Captare"), "").join("/"));
        let upload_link = |auth: &str| {
            // Make sure the folder exists (ignore errors: it usually does).
            match ctx.send(Request::post(format!("{server}/api2/repos/{repo}/dir/?p={}", pct(&dir))).header("Authorization", auth).form(&[("operation", "mkdir"), ("create_parents", "true")])) {
                Ok(r) if r.is_success() => log::debug!("seafile: created folder {dir}"),
                Ok(r) => log::debug!("seafile: folder {dir} not created, it probably exists (HTTP {})", r.status),
                Err(e) => log::debug!("seafile: creating folder {dir} failed, going on: {e:#}"),
            }
            ctx.send(Request::get(format!("{server}/api2/repos/{repo}/upload-link/?p={}", pct(&dir))).header("Authorization", auth))
        };
        let mut l = upload_link(&auth)?;
        if cached.is_some() && can_login && matches!(l.status, 401 | 403) {
            // The remembered token is not accepted any more: log in again once.
            log::warn!("seafile: the remembered token is not accepted (HTTP {}), signing in again", l.status);
            auth = login()?;
            l = upload_link(&auth)?;
        }
        let link: String = serde_json::from_str(&l.body).map_err(|_| anyhow!("Seafile: no upload link: {}", snippet(&l.body)))?;
        let m = Multipart::new().data("file", data).text("parent_dir", &dir).text("replace", "0");
        let up = ctx.send(Request::post(format!("{link}?ret-json=1")).header("Authorization", auth.clone()).multipart(m))?;
        if !up.is_success() {
            bail!("Seafile upload failed (HTTP {}): {}", up.status, snippet(&up.body));
        }
        let stored = up.json().ok().and_then(|v| v.pointer("/0/name").and_then(|n| n.as_str()).map(str::to_string)).unwrap_or_else(|| data.name().to_string());
        let file_path = if dir == "/" { format!("/{stored}") } else { format!("{dir}/{stored}") };
        let mut url = format!("{server}/lib/{repo}/file{}", file_path.split('/').map(pct).collect::<Vec<_>>().join("/"));
        let mut no_link = None;
        let mut share_token = None;
        if ctx.opt_bool("share", true) {
            let s = ctx.send(
                Request::post(format!("{server}/api/v2.1/share-links/"))
                    .header("Authorization", auth)
                    .json(&serde_json::json!({"repo_id": repo, "path": file_path})),
            );
            match s.and_then(|s| {
                let v = s.json()?;
                let link = json_str(&v, &["link"]).map(str::to_string).ok_or_else(|| anyhow!("HTTP {}: {}", s.status, snippet(&s.body)))?;
                Ok((link, json_str(&v, &["token"]).map(str::to_string)))
            }) {
                Ok((l, t)) => {
                    url = l;
                    share_token = t;
                }
                Err(e) => no_link = Some(e),
            }
        }
        let mut r = UploadResult::with_url("Seafile", url, &up.body);
        r.handle = handle([("repo", Some(repo.clone())), ("path", Some(file_path.clone())), ("share_token", share_token)]);
        if let Some(e) = no_link {
            r.warn("creating the share link failed", &e);
        }
        // Seafile renames on a clash ("shot (1).png"): the archive finds the file by this.
        r.remote_name = Some(stored);
        r.updated_secrets = updated;
        Ok(r)
    }
    fn remote_actions(&self, r: &Remote) -> Vec<RemoteAction> {
        let mut v = vec![];
        if r.get("repo").is_some() && r.get("path").is_some() {
            v.push(RemoteAction::Delete);
        }
        if r.get("share_token").is_some() {
            v.push(RemoteAction::StopSharing);
        }
        v
    }
    fn remote_action(&self, ctx: &UploadContext, r: &Remote, a: RemoteAction) -> Result<Done> {
        let server = base(&ctx.opt("url"));
        // The remembered token, else a sign-in for this call only.
        let auth = match ctx.secret("seafile", "token") {
            Some(t) => format!("Token {t}"),
            None => {
                let pass = need(ctx.secret("seafile", "password"), "Seafile password")?;
                let resp = ctx.send(Request::post(format!("{server}/api2/auth-token/")).form(&[("username", ctx.opt("username").as_str()), ("password", pass)]))?;
                let t = json_str(&resp.json()?, &["token"]).ok_or_else(|| anyhow!("Seafile login failed: {}", snippet(&resp.body)))?.to_string();
                hide_values([t.as_str()]);
                format!("Token {t}")
            }
        };
        let req = match a {
            RemoteAction::StopSharing => Request::delete(format!("{server}/api/v2.1/share-links/{}/", pct(r.need("share_token")?))),
            _ => {
                let repo = r.need("repo")?;
                if !repo.chars().all(|c| c.is_ascii_hexdigit() || c == '-') {
                    bail!("invalid Seafile library ID");
                }
                Request::delete(format!("{server}/api2/repos/{repo}/file/?p={}", pct(r.need("path")?)))
            }
        };
        ok_or_gone("Seafile", &ctx.send(req.header("Authorization", auth))?, true)?;
        Ok(Done::Done)
    }
}

// ------------------------------------------------------------------------------ Immich

pub struct Immich;

impl Uploader for Immich {
    fn id(&self) -> String {
        "immich".into()
    }
    fn name(&self) -> String {
        "Immich".into()
    }
    fn kinds(&self) -> Vec<DataKind> {
        vec![DataKind::Image, DataKind::File]
    }
    fn category(&self) -> Category {
        Category::SelfHosted
    }
    fn fields(&self) -> Vec<SettingField> {
        vec![
            SettingField::new("url", "Server URL", Text).help("e.g. https://photos.example.com"),
            SettingField::new("api_key", "API Key", Secret).help("Account Settings → API Keys (needs asset.upload and sharedLink.create; asset.delete and sharedLink.delete to delete from History)"),
            SettingField::new("share", "Create a Shared Link", Bool).default("true"),
            SettingField::new("show_metadata", "Show Metadata on Shared Link", Bool).default("false"),
        ]
    }
    fn is_configured(&self, o: &toml::Table, s: &Secrets) -> bool {
        has_fields("immich", o, s, &["api_key"], &["url"])
    }
    fn upload(&self, ctx: &UploadContext, data: &UploadData) -> Result<UploadResult> {
        let server = base(&ctx.opt("url"));
        let key = need(ctx.secret("immich", "api_key"), "Immich API key")?.to_string();
        let now = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
        let dev_id = format!("Captare-{}", uuid::Uuid::new_v4().simple());
        let m = Multipart::new()
            .data("assetData", data)
            .text("deviceAssetId", &dev_id)
            .text("deviceId", "Captare")
            .text("fileCreatedAt", &now)
            .text("fileModifiedAt", &now)
            .text("isFavorite", "false")
            .text("filename", data.name());
        let r = ctx.send(Request::post(format!("{server}/api/assets")).header("x-api-key", key.clone()).header("Accept", "application/json").multipart(m))?;
        if !r.is_success() {
            bail!("Immich upload failed (HTTP {}): {}", r.status, snippet(&r.body));
        }
        let id = json_str(&r.json()?, &["id"]).ok_or_else(|| anyhow!("Immich returned no asset id"))?.to_string();
        log::debug!("immich: {} (HTTP {})", if r.status == 200 { "the server has this file already" } else { "stored" }, r.status);
        let mut res = UploadResult::with_url("Immich", format!("{server}/photos/{}", pct(&id)), &r.body);
        res.handle = handle([("asset_id", Some(id.clone()))]);
        let share = || -> Result<(String, Option<String>)> {
            let s = ctx.send(
                Request::post(format!("{server}/api/shared-links"))
                    .header("x-api-key", key)
                    .json(&serde_json::json!({"type": "INDIVIDUAL", "assetIds": [id], "allowUpload": false, "allowDownload": true, "showMetadata": ctx.opt_bool("show_metadata", false)})),
            )?;
            let v = s.json()?;
            let k = json_str(&v, &["key"]).ok_or_else(|| anyhow!("Immich: shared link failed: {}", snippet(&s.body)))?.to_string();
            hide_values([k.as_str()]);
            Ok((format!("{server}/share/{}", pct(&k)), json_str(&v, &["id"]).map(str::to_string)))
        };
        if ctx.opt_bool("share", true) {
            match share() {
                Ok((link, link_id)) => {
                    res.url = Some(link);
                    res.handle.extend(handle([("link_id", link_id)]));
                }
                Err(e) => res.warn("creating the share link failed", &e),
            }
        }
        Ok(res)
    }
    fn remote_actions(&self, r: &Remote) -> Vec<RemoteAction> {
        let mut v = vec![];
        if immich_asset(r).is_some() {
            v.push(RemoteAction::Delete);
        }
        if r.get("link_id").is_some() {
            v.push(RemoteAction::StopSharing);
        }
        v
    }
    fn remote_action(&self, ctx: &UploadContext, r: &Remote, a: RemoteAction) -> Result<Done> {
        let server = base(&ctx.opt("url"));
        let key = need(ctx.secret("immich", "api_key"), "Immich API key")?;
        let req = match a {
            RemoteAction::StopSharing => Request::delete(format!("{server}/api/shared-links/{}", pct(r.need("link_id")?))),
            // To Immich's trash, where it can be restored.
            _ => Request::delete(format!("{server}/api/assets")).json(&serde_json::json!({"ids": [immich_asset(r).ok_or_else(|| anyhow!("no Immich asset id"))?], "force": false})),
        };
        let resp = ctx.send(req.header("x-api-key", key).header("Accept", "application/json"))?;
        if resp.status == 403 {
            bail!("Immich refused it: the API key needs the {} permission", if a == RemoteAction::StopSharing { "sharedLink.delete" } else { "asset.delete" });
        }
        ok_or_gone("Immich", &resp, true)?;
        Ok(Done::Done)
    }
}

/// The Immich asset id: kept in the handle, or (older entries without a share link) the
/// last part of the link `<server>/photos/<id>`.
fn immich_asset(r: &Remote) -> Option<String> {
    r.get("asset_id").map(str::to_string).or_else(|| {
        let u = r.url.as_deref()?;
        let id = u.split("/photos/").nth(1)?.trim_end_matches('/');
        (!id.is_empty() && id.chars().all(|c| c.is_ascii_hexdigit() || c == '-')).then(|| id.to_string())
    })
}

// ------------------------------------------------------------------------------ Plik

pub struct Plik;

impl Uploader for Plik {
    fn id(&self) -> String {
        "plik".into()
    }
    fn name(&self) -> String {
        "Plik".into()
    }
    fn kinds(&self) -> Vec<DataKind> {
        ALL_FILES.to_vec()
    }
    fn category(&self) -> Category {
        Category::SelfHosted
    }
    fn fields(&self) -> Vec<SettingField> {
        vec![
            SettingField::new("url", "Server URL", Text).help("e.g. https://plik.example.com"),
            SettingField::new("token", "API Token (optional)", Secret),
            SettingField::new("ttl", "Expire After (seconds, -1 = never)", Number).default("86400"),
            SettingField::new("one_shot", "Delete After First Download", Bool).default("false"),
            SettingField::new("removable", "Removable", Bool).default("true"),
            SettingField::new("login", "Protect with Login (optional)", Text),
            SettingField::new("password", "Protection Password", Secret),
            SettingField::new("comment", "Comment", Text),
        ]
    }
    fn is_configured(&self, o: &toml::Table, s: &Secrets) -> bool {
        has_fields("plik", o, s, &[], &["url"])
    }
    fn upload(&self, ctx: &UploadContext, data: &UploadData) -> Result<UploadResult> {
        let server = base(&ctx.opt("url"));
        let ttl: i64 = ctx.opt_or("ttl", "86400").trim().parse().unwrap_or(86400);
        let mut meta = serde_json::json!({
            // Plik ≥ 1.3 takes `files` as an array (older servers used a map keyed by a client id).
            "files": [{"fileName": data.name(), "fileType": data.mime(), "fileSize": data.len().unwrap_or(0)}],
            "oneShot": ctx.opt_bool("one_shot", false),
            "removable": ctx.opt_bool("removable", true),
            "ttl": ttl,
        });
        let comment = ctx.opt("comment");
        if !comment.trim().is_empty() {
            meta["comments"] = comment.into();
        }
        let login = ctx.opt("login");
        if !login.trim().is_empty() {
            meta["login"] = login.into();
            meta["password"] = ctx.secret("plik", "password").unwrap_or("").into();
        }
        let mut req = Request::post(format!("{server}/upload")).json(&meta);
        if let Some(t) = ctx.secret("plik", "token") {
            req = req.header("X-PlikToken", t);
        }
        let r = ctx.send(req)?;
        let v = r.json()?;
        let id = json_str(&v, &["id"]).ok_or_else(|| anyhow!("Plik: {}", snippet(&r.body)))?.to_string();
        let token = json_str(&v, &["uploadToken"]).unwrap_or_default().to_string();
        let file_id = v
            .get("files")
            .and_then(|f| f.as_object().and_then(|o| o.values().next().cloned()).or_else(|| f.get(0).cloned()))
            .and_then(|f| f.get("id").and_then(|i| i.as_str()).map(str::to_string))
            .ok_or_else(|| anyhow!("Plik returned no file id"))?;
        // The ids make up the link.
        hide_values([token.as_str(), id.as_str(), file_id.as_str()]);
        log::debug!("plik: upload created, kept for {ttl} s");
        let path = format!("/file/{}/{}/{}", pct(&id), pct(&file_id), pct(data.name()));
        let up = ctx.send(Request::post(format!("{server}{path}")).header("X-UploadToken", token.clone()).multipart(Multipart::new().data("file", data)))?;
        if !up.is_success() {
            bail!("Plik upload failed (HTTP {}): {}", up.status, snippet(&up.body));
        }
        let mut res = UploadResult::with_url("Plik", format!("{server}{path}"), &up.body);
        // The upload's own token removes it (when it was made removable).
        if ctx.opt_bool("removable", true) {
            res.handle = handle([("upload_id", Some(id)), ("upload_token", Some(token))]);
        }
        Ok(res)
    }
    fn remote_actions(&self, r: &Remote) -> Vec<RemoteAction> {
        if r.get("upload_id").is_some() && r.get("upload_token").is_some() { vec![RemoteAction::Delete] } else { vec![] }
    }
    fn remote_action(&self, ctx: &UploadContext, r: &Remote, _: RemoteAction) -> Result<Done> {
        let server = base(&ctx.opt("url"));
        let mut req = Request::delete(format!("{server}/upload/{}", pct(r.need("upload_id")?))).header("X-UploadToken", r.need("upload_token")?);
        if let Some(t) = ctx.secret("plik", "token") {
            req = req.header("X-PlikToken", t);
        }
        ok_or_gone("Plik", &ctx.send(req)?, true)?;
        Ok(Done::Done)
    }
}

// ------------------------------------------------------------------------------ Chevereto

pub struct Chevereto;

impl Uploader for Chevereto {
    fn id(&self) -> String {
        "chevereto".into()
    }
    fn name(&self) -> String {
        "Chevereto".into()
    }
    fn kinds(&self) -> Vec<DataKind> {
        vec![DataKind::Image]
    }
    fn category(&self) -> Category {
        Category::SelfHosted
    }
    fn fields(&self) -> Vec<SettingField> {
        vec![
            SettingField::new("url", "Upload API URL", Text).help("e.g. https://img.example.com/api/1/upload"),
            SettingField::new("api_key", "API Key", Secret),
            SettingField::new("direct", "Direct Image Link", Bool).default("true"),
        ]
    }
    fn is_configured(&self, o: &toml::Table, s: &Secrets) -> bool {
        has_fields("chevereto", o, s, &["api_key"], &["url"])
    }
    fn upload(&self, ctx: &UploadContext, data: &UploadData) -> Result<UploadResult> {
        let url = ctx.opt("url");
        let url = if url.contains("://") { url } else { format!("https://{url}") };
        let key = need(ctx.secret("chevereto", "api_key"), "Chevereto API key")?.to_string();
        let r = ctx.send(Request::post(url).header("X-API-Key", key.clone()).multipart(Multipart::new().text("key", &key).text("format", "json").data("source", data)))?;
        let v = r.json()?;
        let img = v.get("image").ok_or_else(|| anyhow!("Chevereto: {}", json_str(&v, &["error", "message"]).map(str::to_string).unwrap_or_else(|| snippet(&r.body))))?;
        let link = if ctx.opt_bool("direct", true) { json_str(img, &["url"]) } else { json_str(img, &["url_viewer"]).or(json_str(img, &["url"])) };
        let mut res = UploadResult::with_url("Chevereto", link.ok_or_else(|| anyhow!("Chevereto returned no URL"))?, &r.body);
        res.thumbnail_url = json_str(img, &["thumb", "url"]).map(str::to_string);
        res.deletion_url = json_str(img, &["delete_url"]).map(str::to_string);
        Ok(res)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mock::{serve, Env, Reply};
    use std::sync::Arc;

    fn png() -> UploadData {
        UploadData::Bytes { data: Arc::new(b"PNG".to_vec()), name: "a b.png".into(), mime: "image/png".into() }
    }

    #[test]
    fn azure_shared_key_and_sas() {
        let (base, rx) = serve(2, |_| Reply { status: 201, headers: vec![], body: String::new() });
        let mut env = Env::new();
        for (k, v) in [("account", "acct"), ("container", "shots"), ("path", "x"), ("api_base", base.as_str())] {
            env.options.insert(k.into(), v.into());
        }
        env.secrets.set("azure.access_key", b64().encode(b"secretkey"));
        let r = Azure.upload(&env.ctx(), &png()).unwrap();
        assert_eq!(r.url.as_deref(), Some("https://acct.blob.core.windows.net/shots/x/a%20b.png"));
        let req = rx.recv().unwrap();
        assert!(req.header("authorization").unwrap().starts_with("SharedKey acct:"));
        assert_eq!(req.header("x-ms-blob-type"), Some("BlockBlob"));
        env.secrets.set("azure.sas", "sv=2022&sig=abc");
        Azure.upload(&env.ctx(), &png()).unwrap();
        let req = rx.recv().unwrap();
        assert!(req.path.ends_with("?sv=2022&sig=abc") && req.header("authorization").is_none());
    }

    #[test]
    fn b2_flow() {
        let me = Arc::new(std::sync::Mutex::new(String::new()));
        let me2 = me.clone();
        let (base, rx) = serve(3, move |r| {
            let b = me2.lock().unwrap().clone();
            if r.path.contains("authorize") {
                Reply::ok(&format!(r#"{{"authorizationToken":"T","apiUrl":"{b}","downloadUrl":"https://f.example","accountId":"A","allowed":{{"bucketId":"B1"}}}}"#))
            } else if r.path.contains("get_upload_url") {
                Reply::ok(&format!(r#"{{"uploadUrl":"{b}/up","authorizationToken":"UT"}}"#))
            } else {
                Reply::ok("{}")
            }
        });
        *me.lock().unwrap() = base.clone();
        let mut env = Env::new();
        env.options.insert("bucket".into(), "pics".into());
        env.options.insert("path".into(), "".into());
        env.options.insert("api_base".into(), base.into());
        env.secrets.set("b2.key_id", "k");
        env.secrets.set("b2.app_key", "s");
        let r = BackblazeB2.upload(&env.ctx(), &png()).unwrap();
        assert_eq!(r.url.as_deref(), Some("https://f.example/file/pics/a%20b.png"));
        let auth = rx.recv().unwrap();
        assert!(auth.header("authorization").unwrap().starts_with("Basic "));
        rx.recv().unwrap();
        let up = rx.recv().unwrap();
        assert_eq!(up.header("authorization"), Some("UT"));
        assert_eq!(up.header("x-bz-content-sha1").unwrap(), sha1_of(&png()).unwrap());
        assert_eq!(up.header("x-bz-file-name"), Some("a%20b.png"));
    }

    #[test]
    fn immich_upload_and_share() {
        let (base, rx) = serve(2, |r| if r.path == "/api/assets" { Reply::ok(r#"{"id":"AS1"}"#) } else { Reply::ok(r#"{"key":"K9"}"#) });
        let mut env = Env::new();
        env.options.insert("url".into(), base.clone().into());
        env.secrets.set("immich.api_key", "KEY");
        let r = Immich.upload(&env.ctx(), &png()).unwrap();
        assert_eq!(r.url, Some(format!("{base}/share/K9")));
        let up = rx.recv().unwrap();
        assert_eq!(up.header("x-api-key"), Some("KEY"));
        let share = rx.recv().unwrap();
        assert!(String::from_utf8_lossy(&share.body).contains("\"AS1\""));
    }

    #[test]
    fn plik_two_step() {
        let (base, rx) = serve(2, |r| if r.path == "/upload" { Reply::ok(r#"{"id":"U1","uploadToken":"TOK","files":{"x":{"id":"F1"}}}"#) } else { Reply::ok("{}") });
        let mut env = Env::new();
        env.options.insert("url".into(), base.clone().into());
        let r = Plik.upload(&env.ctx(), &png()).unwrap();
        assert_eq!(r.url, Some(format!("{base}/file/U1/F1/a%20b.png")));
        rx.recv().unwrap();
        let up = rx.recv().unwrap();
        assert_eq!(up.header("x-uploadtoken"), Some("TOK"));
    }
}
