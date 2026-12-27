//! Anonymous / API-key image and file hosts.

use anyhow::{anyhow, bail, Result};
use captare_core::config::Secrets;

use super::{base, json_str, need, plain_url};
use crate::http::{snippet, Request};
use crate::multipart::Multipart;
use crate::FieldKind::*;
use crate::remote::{ok_or_gone, Done, Remote, RemoteAction};
use crate::{has_fields, DataKind, SettingField, UploadContext, UploadData, UploadResult, Uploader};

const IMAGE_FILE: &[DataKind] = &[DataKind::Image, DataKind::File, DataKind::Text];

// ------------------------------------------------------------------------------ Imgur

pub struct Imgur;

impl Uploader for Imgur {
    fn id(&self) -> String {
        "imgur".into()
    }
    fn name(&self) -> String {
        "Imgur".into()
    }
    fn kinds(&self) -> Vec<DataKind> {
        vec![DataKind::Image]
    }
    fn fields(&self) -> Vec<SettingField> {
        vec![
            SettingField::new("client_id", "Client ID", Secret)
                .help("Register an application at https://api.imgur.com/oauth2/addclient (callback URL http://127.0.0.1:41785/callback). The client ID alone allows anonymous uploads."),
            SettingField::new("client_secret", "Client Secret (for account uploads)", Secret),
            SettingField::new("sign_in", "Account (optional)", OAuthSignIn),
            crate::anonymous_field("Uploads don't go to your account, though you stay signed in. Needs the client ID; they can still be deleted from History."),
            SettingField::new("album", "Album (account uploads)", Text).help("The album's address or its ID, such as https://imgur.com/a/AbCdE12. Empty: no album."),
            SettingField::new("direct_link", "Use Direct Link", Bool).default("true"),
        ]
    }
    fn category(&self) -> crate::Category {
        crate::Category::Popular
    }
    fn oauth(&self) -> Option<crate::oauth::Flow> {
        Some(crate::oauth::Flow::OAuth2(&crate::oauth::IMGUR))
    }
    fn is_configured(&self, o: &toml::Table, s: &Secrets) -> bool {
        has_fields("imgur", o, s, &["client_id"], &[]) || (has_fields("imgur", o, s, &["access_token"], &[]) && !crate::option_bool(o, "anonymous"))
    }
    fn upload(&self, ctx: &UploadContext, data: &UploadData) -> Result<UploadResult> {
        let mut updated = vec![];
        log::debug!("imgur: uploading {}", if ctx.account_secret("imgur", "access_token").is_some() { "to the signed-in account" } else { "anonymously" });
        let auth = if ctx.account_secret("imgur", "access_token").is_some() {
            let (t, u) = crate::oauth::bearer(ctx, "imgur", &crate::oauth::IMGUR)?;
            updated = u;
            format!("Bearer {t}")
        } else {
            format!("Client-ID {}", need(ctx.secret("imgur", "client_id"), "Imgur client ID")?)
        };
        let field = if data.mime().starts_with("video/") { "video" } else { "image" };
        let mut m = Multipart::new().text("type", "file");
        // Only an account has albums; anonymous uploads go on without.
        if let Some(album) = imgur_album(&ctx.opt("album"))?.filter(|_| ctx.account_secret("imgur", "access_token").is_some()) {
            m = m.text("album", &album);
        }
        let m = m.data(field, data);
        let resp = ctx.send(Request::post(format!("{}/3/image", ctx.api("https://api.imgur.com"))).header("Authorization", auth).multipart(m))?;
        let v = resp.json()?;
        if !resp.is_success() || v.get("success").and_then(|s| s.as_bool()) == Some(false) {
            let msg = json_str(&v, &["data", "error"])
                .map(str::to_string)
                .or_else(|| v.pointer("/data/error/message").and_then(|m| m.as_str()).map(str::to_string))
                .unwrap_or_else(|| snippet(&resp.body));
            bail!("Imgur: {msg}");
        }
        let link = json_str(&v, &["data", "link"]).ok_or_else(|| anyhow!("Imgur response has no link"))?;
        let id = json_str(&v, &["data", "id"]).unwrap_or_default();
        let url = if ctx.opt_bool("direct_link", true) || id.is_empty() {
            link.to_string()
        } else {
            format!("https://imgur.com/{id}")
        };
        let mut r = UploadResult::with_url("Imgur", url, &resp.body);
        r.updated_secrets = updated;
        if let Some(h) = json_str(&v, &["data", "deletehash"]) {
            r.deletion_url = Some(format!("https://imgur.com/delete/{h}"));
            captare_core::logs::hide_values(Some(h));
            r.handle = crate::remote::handle([("deletehash", Some(h.to_string()))]);
        }
        if !id.is_empty() && field == "image" {
            // "m" = medium thumbnail (320x320).
            let ext = link.rsplit('.').next().unwrap_or("jpg");
            r.thumbnail_url = Some(format!("https://i.imgur.com/{id}m.{ext}"));
        }
        Ok(r)
    }
    fn remote_actions(&self, r: &Remote) -> Vec<RemoteAction> {
        if imgur_deletehash(r).is_some() { vec![RemoteAction::Delete] } else { vec![] }
    }
    fn remote_action(&self, ctx: &UploadContext, r: &Remote, _: RemoteAction) -> Result<Done> {
        // The delete hash deletes it, anonymous or not, with the app's client ID (or the
        // account's token when only that is set).
        let hash = imgur_deletehash(r).ok_or_else(|| anyhow!("no Imgur delete hash"))?;
        let auth = match ctx.secret("imgur", "client_id") {
            Some(id) => format!("Client-ID {id}"),
            None => format!("Bearer {}", crate::oauth::bearer(ctx, "imgur", &crate::oauth::IMGUR)?.0),
        };
        let resp = ctx.send(Request::delete(format!("{}/3/image/{}", ctx.api("https://api.imgur.com"), crate::http::pct(&hash))).header("Authorization", auth))?;
        ok_or_gone("Imgur", &resp, true)?;
        Ok(Done::Done)
    }
}

/// The ID in the album setting, which may be the album's address (`…/a/AbCdE12`, or
/// `…/a/some-title-AbCdE12`).
fn imgur_album(s: &str) -> Result<Option<String>> {
    let base = s.trim().split(['?', '#']).next().unwrap_or_default();
    let last = base.trim_end_matches('/').rsplit('/').next().unwrap_or_default();
    let id = last.rsplit('-').next().unwrap_or_default();
    if id.is_empty() {
        return Ok(None);
    }
    if !id.chars().all(|c| c.is_ascii_alphanumeric()) {
        bail!("{s:?} is not an Imgur album");
    }
    Ok(Some(id.to_string()))
}

/// The delete hash of an Imgur upload: kept in its handle, or (older entries) the last part
/// of its deletion link `https://imgur.com/delete/<hash>`.
fn imgur_deletehash(r: &Remote) -> Option<String> {
    if let Some(h) = r.get("deletehash") {
        return Some(h.to_string());
    }
    let d = r.deletion_url.as_deref()?.trim();
    let h = d.strip_prefix("https://imgur.com/delete/")?.trim_end_matches('/');
    (!h.is_empty() && h.chars().all(|c| c.is_ascii_alphanumeric())).then(|| h.to_string())
}

// ------------------------------------------------------------------------------ Catbox

pub struct Catbox;

impl Uploader for Catbox {
    fn category(&self) -> crate::Category {
        crate::Category::Popular
    }
    fn id(&self) -> String {
        "catbox".into()
    }
    fn name(&self) -> String {
        "Catbox".into()
    }
    fn kinds(&self) -> Vec<DataKind> {
        IMAGE_FILE.to_vec()
    }
    fn fields(&self) -> Vec<SettingField> {
        vec![SettingField::new("userhash", "User Hash (optional)", Secret)
            .help("From your catbox.moe account page; uploads are then listed in your account."),
            crate::anonymous_field("Uploads leave the user hash out. They can't be deleted from History then.")]
    }
    fn upload(&self, ctx: &UploadContext, data: &UploadData) -> Result<UploadResult> {
        let mut m = Multipart::new().text("reqtype", "fileupload");
        let account = ctx.account_secret("catbox", "userhash");
        if let Some(h) = account {
            m = m.text("userhash", h);
        }
        m = m.data("fileToUpload", data);
        let mut r = plain_url("Catbox", ctx.send(Request::post(format!("{}/user/api.php", ctx.api("https://catbox.moe"))).multipart(m))?)?;
        // Only files uploaded with the account's user hash can be deleted (with it).
        if account.is_some() {
            r.handle = crate::remote::handle([("file", r.url.as_deref().and_then(last_segment)), ("account", Some("1".into()))]);
        }
        Ok(r)
    }
    fn remote_actions(&self, r: &Remote) -> Vec<RemoteAction> {
        if r.get("account").is_some() && r.get("file").is_some() { vec![RemoteAction::Delete] } else { vec![] }
    }
    fn remote_action(&self, ctx: &UploadContext, r: &Remote, _: RemoteAction) -> Result<Done> {
        let hash = need(ctx.secret("catbox", "userhash"), "Catbox user hash")?;
        let m = Multipart::new().text("reqtype", "deletefiles").text("userhash", hash).text("files", r.need("file")?);
        let resp = ctx.send(Request::post(format!("{}/user/api.php", ctx.api("https://catbox.moe"))).multipart(m))?;
        ok_or_gone("Catbox", &resp, false)?;
        // Catbox answers 200 with a sentence either way.
        let body = resp.body.trim();
        if !body.to_ascii_lowercase().contains("success") {
            bail!("Catbox: {}", snippet(body));
        }
        Ok(Done::Done)
    }
}

// ------------------------------------------------------------------------------ Litterbox

pub struct Litterbox;

impl Uploader for Litterbox {
    fn category(&self) -> crate::Category {
        crate::Category::Popular
    }
    fn id(&self) -> String {
        "litterbox".into()
    }
    fn name(&self) -> String {
        "Litterbox (temporary)".into()
    }
    fn kinds(&self) -> Vec<DataKind> {
        IMAGE_FILE.to_vec()
    }
    fn fields(&self) -> Vec<SettingField> {
        vec![SettingField::new("time", "Expires After", Choice(vec!["1h".into(), "12h".into(), "24h".into(), "72h".into()]))
            .default("24h")]
    }
    fn upload(&self, ctx: &UploadContext, data: &UploadData) -> Result<UploadResult> {
        let time = ctx.opt_or("time", "24h");
        if !matches!(time.as_str(), "1h" | "12h" | "24h" | "72h") {
            bail!("invalid Litterbox expiry {time:?}");
        }
        let m = Multipart::new().text("reqtype", "fileupload").text("time", &time).data("fileToUpload", data);
        plain_url(
            "Litterbox",
            ctx.send(Request::post(format!("{}/resources/internals/api.php", ctx.api("https://litterbox.catbox.moe"))).multipart(m))?,
        )
    }
}

// ------------------------------------------------------------------------------ 0x0.st

pub struct ZeroXZero;

impl Uploader for ZeroXZero {
    fn category(&self) -> crate::Category {
        crate::Category::Popular
    }
    fn id(&self) -> String {
        "0x0".into()
    }
    fn name(&self) -> String {
        "0x0.st".into()
    }
    fn kinds(&self) -> Vec<DataKind> {
        IMAGE_FILE.to_vec()
    }
    fn fields(&self) -> Vec<SettingField> {
        vec![
            SettingField::new("instance", "Instance URL", Text).default("https://0x0.st"),
            SettingField::new("expires", "Expires (hours, optional)", Number),
            SettingField::new("secret", "Hard-to-guess URL", Bool).default("false"),
        ]
    }
    fn upload(&self, ctx: &UploadContext, data: &UploadData) -> Result<UploadResult> {
        let mut m = Multipart::new().data("file", data);
        let exp = ctx.opt("expires");
        if !exp.trim().is_empty() {
            let h: u32 = exp.trim().parse().map_err(|_| anyhow!("0x0 expiry must be a number of hours"))?;
            m = m.text("expires", &h.to_string());
        }
        if ctx.opt_bool("secret", false) {
            m = m.text("secret", "");
        }
        let url = base(&ctx.opt_or("instance", "https://0x0.st"));
        let resp = ctx.send(Request::post(url).header("User-Agent", crate::http::USER_AGENT).multipart(m))?;
        let token = resp.header("x-token").map(str::to_string);
        log::debug!("0x0: {} management token in the answer", if token.is_some() { "a" } else { "no" });
        captare_core::logs::hide_values(token.as_deref());
        let mut r = plain_url("0x0.st", resp)?;
        if let Some(t) = token {
            r.response = format!("X-Token: {t}\n{}", r.response);
            r.deletion_url = r.url.as_deref().map(|u| zero_x_zero_deletion(u, &t));
            r.handle = crate::remote::handle([("token", Some(t))]);
        }
        Ok(r)
    }
    fn remote_actions(&self, r: &Remote) -> Vec<RemoteAction> {
        if zero_x_zero_token(r).is_some() && r.url.is_some() { vec![RemoteAction::Delete] } else { vec![] }
    }
    fn remote_action(&self, ctx: &UploadContext, r: &Remote, _: RemoteAction) -> Result<Done> {
        // Only the upload's own token goes to its own link; no account is involved.
        let token = zero_x_zero_token(r).ok_or_else(|| anyhow!("no 0x0.st management token"))?;
        let url = r.url.as_deref().ok_or_else(|| anyhow!("no link"))?;
        let url = url.split('#').next().unwrap_or(url);
        let resp = ctx.send(Request::post(url).header("User-Agent", crate::http::USER_AGENT).form(&[("token", &token), ("delete", "")]))?;
        ok_or_gone("0x0.st", &resp, true)?;
        Ok(Done::Done)
    }
}

/// The management token of a 0x0.st upload: kept in its handle, or (older entries) in its
/// deletion link's fragment (see [`zero_x_zero_deletion`]).
fn zero_x_zero_token(r: &Remote) -> Option<String> {
    if let Some(t) = r.get("token") {
        return Some(t.to_string());
    }
    let frag = r.deletion_url.as_deref()?.split_once("#token=")?.1;
    let t = url::form_urlencoded::parse(format!("t={frag}").as_bytes()).next()?.1.into_owned();
    (!t.is_empty()).then_some(t)
}

/// The last part of a link's path (`https://files.catbox.moe/ab12.png` → `ab12.png`).
pub(crate) fn last_segment(u: &str) -> Option<String> {
    let path = url::Url::parse(u).ok()?.path().trim_end_matches('/').to_string();
    path.rsplit('/').next().filter(|s| !s.is_empty()).map(str::to_string)
}

/// 0x0 deletes a file (or changes its expiry) with a POST of the management token from
/// the upload's answer to the file's own link; no link can do that. The answer isn't kept,
/// so the token goes into the deletion link's fragment, `<link>#token=<token>`: it stays in
/// the history with the upload, and is never sent anywhere when the link is opened.
fn zero_x_zero_deletion(url: &str, token: &str) -> String {
    format!("{}#token={}", url.split('#').next().unwrap_or(url), crate::http::pct(token))
}

// ------------------------------------------------------------------------------ Pomf family

fn pomf_upload(ctx: &UploadContext, host: &str, endpoint: &str, prefix: &str, data: &UploadData) -> Result<UploadResult> {
    let m = Multipart::new().data("files[]", data);
    let resp = ctx.send(Request::post(endpoint).multipart(m))?;
    let v = resp.json()?;
    if !resp.is_success() || v.get("success").and_then(|s| s.as_bool()) != Some(true) {
        let msg = json_str(&v, &["description"]).map(str::to_string).unwrap_or_else(|| snippet(&resp.body));
        bail!("{host}: {msg}");
    }
    let url = json_str(&v, &["files", "0", "url"]).ok_or_else(|| anyhow!("{host}: response has no URL"))?;
    let url = if url.starts_with("http") { url.to_string() } else { format!("{}/{}", base(prefix), url.trim_start_matches('/')) };
    Ok(UploadResult::with_url(host, url, &resp.body))
}

pub struct Uguu;

impl Uploader for Uguu {
    fn category(&self) -> crate::Category {
        crate::Category::Popular
    }
    fn id(&self) -> String {
        "uguu".into()
    }
    fn name(&self) -> String {
        "Uguu (temporary)".into()
    }
    fn kinds(&self) -> Vec<DataKind> {
        IMAGE_FILE.to_vec()
    }
    fn upload(&self, ctx: &UploadContext, data: &UploadData) -> Result<UploadResult> {
        pomf_upload(ctx, "Uguu", &format!("{}/upload", ctx.api("https://uguu.se")), "", data)
    }
}

pub struct Pomf;

impl Uploader for Pomf {
    fn category(&self) -> crate::Category {
        crate::Category::SelfHosted
    }
    fn id(&self) -> String {
        "pomf".into()
    }
    fn name(&self) -> String {
        "Pomf-compatible host".into()
    }
    fn kinds(&self) -> Vec<DataKind> {
        IMAGE_FILE.to_vec()
    }
    fn fields(&self) -> Vec<SettingField> {
        vec![
            SettingField::new("upload_url", "Upload Endpoint", Text).help("e.g. https://pomf.example/upload.php"),
            SettingField::new("result_prefix", "URL Prefix for Relative Results", Text),
        ]
    }
    fn is_configured(&self, o: &toml::Table, s: &Secrets) -> bool {
        has_fields("pomf", o, s, &[], &["upload_url"])
    }
    fn upload(&self, ctx: &UploadContext, data: &UploadData) -> Result<UploadResult> {
        pomf_upload(ctx, "Pomf", &ctx.opt("upload_url"), &ctx.opt("result_prefix"), data)
    }
}

// ------------------------------------------------------------------------------ ImgBB

pub struct ImgBB;

impl Uploader for ImgBB {
    fn category(&self) -> crate::Category {
        crate::Category::Popular
    }
    fn id(&self) -> String {
        "imgbb".into()
    }
    fn name(&self) -> String {
        "ImgBB".into()
    }
    fn kinds(&self) -> Vec<DataKind> {
        vec![DataKind::Image]
    }
    fn fields(&self) -> Vec<SettingField> {
        vec![
            SettingField::new("api_key", "API Key", Secret).help("From https://api.imgbb.com/"),
            SettingField::new("expiration", "Expiration (seconds, 60-15552000, optional)", Number),
        ]
    }
    fn is_configured(&self, o: &toml::Table, s: &Secrets) -> bool {
        has_fields("imgbb", o, s, &["api_key"], &[])
    }
    fn upload(&self, ctx: &UploadContext, data: &UploadData) -> Result<UploadResult> {
        let key = need(ctx.secret("imgbb", "api_key"), "ImgBB API key")?;
        let mut url = url::Url::parse(&format!("{}/1/upload", ctx.api("https://api.imgbb.com")))?;
        url.query_pairs_mut().append_pair("key", key);
        let exp = ctx.opt("expiration");
        if !exp.trim().is_empty() {
            let e: u32 = exp.trim().parse().map_err(|_| anyhow!("ImgBB expiration must be a number"))?;
            url.query_pairs_mut().append_pair("expiration", &e.clamp(60, 15_552_000).to_string());
        }
        let resp = ctx.send(Request::post(url.to_string()).multipart(Multipart::new().data("image", data)))?;
        let v = resp.json()?;
        if !resp.is_success() {
            bail!("ImgBB: {}", json_str(&v, &["error", "message"]).map(str::to_string).unwrap_or_else(|| snippet(&resp.body)));
        }
        let link = json_str(&v, &["data", "url"]).ok_or_else(|| anyhow!("ImgBB response has no URL"))?;
        let mut r = UploadResult::with_url("ImgBB", link, &resp.body);
        r.thumbnail_url = json_str(&v, &["data", "thumb", "url"]).map(str::to_string);
        r.deletion_url = json_str(&v, &["data", "delete_url"]).map(str::to_string);
        Ok(r)
    }
}
