//! More image/file hosts from ShareX: ImageShack, Flickr, vgy.me, Puush, MediaFire,
//! Pushbullet, SendSpace, Lambda, img.fish, Streamable, s-ul.eu, transfer.sh.

use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Result};
use captare_core::config::Secrets;
use captare_core::logs::hide_values;
use ureq::http::Method;

use super::{base, json_str, need};
use crate::http::{pct, snippet, Request};
use crate::multipart::Multipart;
use crate::oauth::{self, Flow};
use crate::FieldKind::*;
use crate::remote::{ok_or_gone, Done, Remote, RemoteAction};
use crate::{has_fields, Category, DataKind, SettingField, UploadContext, UploadData, UploadResult, Uploader};

const ALL_FILES: &[DataKind] = &[DataKind::Image, DataKind::File, DataKind::Text];

fn https(u: &str) -> String {
    let u = u.trim();
    if u.starts_with("//") {
        format!("https:{u}")
    } else if u.contains("://") {
        u.to_string()
    } else {
        format!("https://{u}")
    }
}

// ------------------------------------------------------------------------------ ImageShack

pub struct ImageShack;

impl Uploader for ImageShack {
    fn id(&self) -> String {
        "imageshack".into()
    }
    fn name(&self) -> String {
        "ImageShack".into()
    }
    fn kinds(&self) -> Vec<DataKind> {
        vec![DataKind::Image]
    }
    fn category(&self) -> Category {
        Category::Popular
    }
    fn help_url(&self) -> Option<&'static str> {
        Some("https://imageshack.com/contact/api")
    }
    fn fields(&self) -> Vec<SettingField> {
        vec![
            SettingField::new("api_key", "API Key", Secret).help("Request one at https://imageshack.com/contact/api"),
            SettingField::new("username", "Username / Email", Text),
            SettingField::new("password", "Password", Secret),
            SettingField::new("public", "Public", Bool).default("false"),
        ]
    }
    fn is_configured(&self, o: &toml::Table, s: &Secrets) -> bool {
        has_fields("imageshack", o, s, &["api_key", "password"], &["username"])
    }
    fn upload(&self, ctx: &UploadContext, data: &UploadData) -> Result<UploadResult> {
        let api = ctx.api("https://api.imageshack.com");
        let key = need(ctx.secret("imageshack", "api_key"), "ImageShack API key")?.to_string();
        let mut updated = vec![];
        let login = || -> Result<String> {
            let r = ctx.send(Request::post(format!("{api}/v2/user/login")).multipart(
                Multipart::new().text("user", &ctx.opt("username")).text("password", need(ctx.secret("imageshack", "password"), "password")?),
            ))?;
            let t = json_str(&r.json()?, &["result", "auth_token"]).ok_or_else(|| anyhow!("ImageShack login failed: {}", snippet(&r.body)))?.to_string();
            hide_values([t.as_str()]);
            log::debug!("imageshack: signed in");
            Ok(t)
        };
        let send = |auth: &str| -> Result<(crate::http::Response, serde_json::Value)> {
            let m = Multipart::new()
                .text("api_key", &key)
                .text("auth_token", auth)
                .text("public", if ctx.opt_bool("public", false) { "y" } else { "n" })
                .data("file", data);
            let r = ctx.send(Request::post(format!("{api}/v2/images")).multipart(m))?;
            let v = r.json()?;
            Ok((r, v))
        };
        let ok = |v: &serde_json::Value| v.get("success").and_then(|s| s.as_bool()) == Some(true);
        let (user, pass) = (ctx.opt("username"), ctx.secret("imageshack", "password").unwrap_or_default());
        let who = [user.as_str(), pass];
        let mark = ctx.secret("imageshack", "login");
        // Only a session of the login that is set now (without a mark it can't be told).
        let cached = ctx.secret("imageshack", "auth_token").filter(|t| mark.is_some() && !super::from_other_login(mark, t, &who));
        let mut remember = |t: &str| {
            updated.push(("imageshack.auth_token".to_string(), t.to_string()));
            updated.push(("imageshack.login".to_string(), super::login_mark(t, &who)));
        };
        let (r, v) = match cached {
            Some(cached) => {
                let (r, v) = send(cached)?;
                if ok(&v) {
                    (r, v)
                } else {
                    // The remembered session may have expired: log in again once.
                    log::warn!("imageshack: refused with the remembered session (HTTP {}), signing in again", r.status);
                    let t = login()?;
                    remember(&t);
                    send(&t)?
                }
            }
            None => {
                let t = login()?;
                remember(&t);
                send(&t)?
            }
        };
        if !ok(&v) {
            bail!("ImageShack: {}", v.pointer("/error/error_message").and_then(|m| m.as_str()).map(str::to_string).unwrap_or_else(|| snippet(&r.body)));
        }
        let img = v.pointer("/result/images/0").ok_or_else(|| anyhow!("ImageShack returned no image"))?;
        let url = match json_str(img, &["direct_link"]) {
            Some(d) => https(d),
            None => format!(
                "https://imagizer.imageshack.com/a/img{}/{}/{}",
                img.get("server").map(|s| s.to_string().trim_matches('"').to_string()).unwrap_or_default(),
                img.get("bucket").map(|s| s.to_string().trim_matches('"').to_string()).unwrap_or_default(),
                json_str(img, &["filename"]).unwrap_or_default()
            ),
        };
        let mut res = UploadResult::with_url("ImageShack", url, &r.body);
        res.updated_secrets = updated;
        Ok(res)
    }
}

// ------------------------------------------------------------------------------ Flickr

pub struct Flickr;

impl Uploader for Flickr {
    fn id(&self) -> String {
        "flickr".into()
    }
    fn name(&self) -> String {
        "Flickr".into()
    }
    fn kinds(&self) -> Vec<DataKind> {
        vec![DataKind::Image]
    }
    fn category(&self) -> Category {
        Category::Popular
    }
    fn help_url(&self) -> Option<&'static str> {
        Some("https://www.flickr.com/services/apps/create/")
    }
    fn oauth(&self) -> Option<Flow> {
        Some(Flow::Flickr)
    }
    fn fields(&self) -> Vec<SettingField> {
        vec![
            SettingField::new("client_id", "API Key", Secret).help("Create an app at https://www.flickr.com/services/apps/create/ and set its callback URL to http://127.0.0.1:41785/callback"),
            SettingField::new("client_secret", "API Secret", Secret),
            SettingField::new("sign_in", "Account", OAuthSignIn),
            SettingField::new("title", "Title", Text),
            SettingField::new("description", "Description", Text),
            SettingField::new("tags", "Tags", Text).help("Space-separated"),
            SettingField::new("is_public", "Public", Bool).default("true"),
            SettingField::new("direct", "Direct Image Link", Bool).default("false"),
        ]
    }
    fn is_configured(&self, _o: &toml::Table, s: &Secrets) -> bool {
        s.get("flickr.oauth_token").is_some() && s.get("flickr.client_id").is_some() && s.get("flickr.client_secret").is_some()
    }
    fn upload(&self, ctx: &UploadContext, data: &UploadData) -> Result<UploadResult> {
        let key = need(ctx.secret("flickr", "client_id"), "Flickr API key")?;
        let secret = need(ctx.secret("flickr", "client_secret"), "Flickr API secret")?;
        let token = need(ctx.secret("flickr", "oauth_token"), "Flickr sign-in")?;
        let token_secret = ctx.secret("flickr", "oauth_token_secret").unwrap_or("");
        let up_url = format!("{}/services/upload/", ctx.api("https://up.flickr.com"));
        let mut params: Vec<(String, String)> = vec![];
        for (k, f) in [("title", "title"), ("description", "description"), ("tags", "tags")] {
            let v = ctx.opt(f);
            if !v.trim().is_empty() {
                params.push((k.into(), v));
            }
        }
        params.push(("is_public".into(), if ctx.opt_bool("is_public", true) { "1" } else { "0" }.into()));
        // The signature base string uses the canonical endpoint even in tests.
        let oauth_params = oauth::oauth1_params("POST", "https://up.flickr.com/services/upload/", &params, key, secret, Some((token, token_secret)), &[]);
        let mut m = Multipart::new();
        for (k, v) in &params {
            m = m.text(k, v);
        }
        m = m.data("photo", data);
        let r = ctx.send(Request::post(up_url).header("Authorization", oauth::oauth1_header(&oauth_params)).multipart(m))?;
        let photo_id = crate::syntax::xml_path(&r.body, "//photoid").map_err(|_| {
            anyhow!("Flickr: {}", crate::syntax::xml_path(&r.body, "//err/@msg").unwrap_or_else(|_| snippet(&r.body)))
        })?;
        let nsid = ctx.secret("flickr", "user_nsid").unwrap_or("me");
        let mut url = format!("https://www.flickr.com/photos/{}/{}", pct(nsid), pct(&photo_id));
        if ctx.opt_bool("direct", false) {
            let rest = "https://api.flickr.com/services/rest";
            let q: Vec<(String, String)> = [("method", "flickr.photos.getSizes"), ("photo_id", photo_id.as_str()), ("format", "json"), ("nojsoncallback", "1")]
                .iter()
                .map(|(a, b)| (a.to_string(), b.to_string()))
                .collect();
            let mut all = oauth::oauth1_params("GET", rest, &q, key, secret, Some((token, token_secret)), &[]);
            all.extend(q);
            let qs = all.iter().map(|(k, v)| format!("{}={}", pct(k), pct(v))).collect::<Vec<_>>().join("&");
            let page = url.clone();
            if let Ok(s) = ctx.send(Request::get(format!("{}/services/rest?{qs}", ctx.api("https://api.flickr.com"))))
                && let Some(src) = s.json().ok().and_then(|v|
            {
                v.pointer("/sizes/size").and_then(|a| a.as_array()).and_then(|a| a.last().cloned()).and_then(|x| x.get("source").and_then(|s| s.as_str()).map(str::to_string))
            }) {
                url = src;
            }
            if url == page {
                log::warn!("flickr: no direct link to the image, using the link to its page");
            }
        }
        let mut res = UploadResult::with_url("Flickr", url, &r.body);
        res.handle = crate::remote::handle([("photo_id", Some(photo_id))]);
        Ok(res)
    }
    fn remote_actions(&self, r: &Remote) -> Vec<RemoteAction> {
        if r.get("photo_id").is_some() { vec![RemoteAction::Delete] } else { vec![] }
    }
    fn remote_action(&self, ctx: &UploadContext, r: &Remote, _: RemoteAction) -> Result<Done> {
        let key = need(ctx.secret("flickr", "client_id"), "Flickr API key")?;
        let secret = need(ctx.secret("flickr", "client_secret"), "Flickr API secret")?;
        let token = need(ctx.secret("flickr", "oauth_token"), "Flickr sign-in")?;
        let token_secret = ctx.secret("flickr", "oauth_token_secret").unwrap_or("");
        let params: Vec<(String, String)> = [("method", "flickr.photos.delete"), ("photo_id", r.need("photo_id")?), ("format", "json"), ("nojsoncallback", "1")]
            .iter()
            .map(|(a, b)| (a.to_string(), b.to_string()))
            .collect();
        // The signature base string uses the canonical endpoint even in tests.
        let o = oauth::oauth1_params("POST", "https://api.flickr.com/services/rest", &params, key, secret, Some((token, token_secret)), &[]);
        let form: Vec<(&str, &str)> = params.iter().map(|(a, b)| (a.as_str(), b.as_str())).collect();
        let resp = ctx.send(Request::post(format!("{}/services/rest", ctx.api("https://api.flickr.com"))).header("Authorization", oauth::oauth1_header(&o)).form(&form))?;
        let v = resp.json().unwrap_or_default();
        match json_str(&v, &["stat"]) {
            Some("ok") => Ok(Done::Done),
            // 1: "Photo not found", it is gone already.
            Some(_) if v.get("code").and_then(|c| c.as_i64()) == Some(1) => Ok(Done::Done),
            // 99: "Insufficient permissions"; sign-ins before deleting was possible allowed writing only.
            Some(_) if v.get("code").and_then(|c| c.as_i64()) == Some(99) => {
                bail!("Flickr: sign in again in Flickr's settings to allow Captare to delete photos")
            }
            _ => bail!("Flickr: {}", json_str(&v, &["message"]).map(str::to_string).unwrap_or_else(|| snippet(&resp.body))),
        }
    }
}

// ------------------------------------------------------------------------------ vgy.me

pub struct Vgyme;

impl Uploader for Vgyme {
    fn id(&self) -> String {
        "vgyme".into()
    }
    fn name(&self) -> String {
        "vgy.me".into()
    }
    fn kinds(&self) -> Vec<DataKind> {
        vec![DataKind::Image]
    }
    fn category(&self) -> Category {
        Category::Popular
    }
    fn fields(&self) -> Vec<SettingField> {
        vec![SettingField::new("user_key", "User Key (optional)", Secret).help("From https://vgy.me/account/details to upload into your account"),
            crate::anonymous_field("Uploads leave the user key out, so they aren't listed in your account.")]
    }
    fn upload(&self, ctx: &UploadContext, data: &UploadData) -> Result<UploadResult> {
        let mut m = Multipart::new().data("file", data);
        if let Some(k) = ctx.account_secret("vgyme", "user_key") {
            m = m.text("userkey", k);
        }
        let r = ctx.send(Request::post(format!("{}/upload", ctx.api("https://vgy.me"))).multipart(m))?;
        let v = r.json()?;
        if v.get("error").and_then(|e| e.as_bool()) == Some(true) {
            bail!("vgy.me: {}", v.get("messages").map(|m| m.to_string()).unwrap_or_else(|| snippet(&r.body)));
        }
        let mut res = UploadResult::with_url("vgy.me", json_str(&v, &["image"]).or(json_str(&v, &["url"])).ok_or_else(|| anyhow!("vgy.me returned no URL"))?, &r.body);
        res.deletion_url = json_str(&v, &["delete"]).map(str::to_string);
        Ok(res)
    }
}

// ------------------------------------------------------------------------------ Puush

pub struct Puush;

impl Uploader for Puush {
    fn id(&self) -> String {
        "puush".into()
    }
    fn name(&self) -> String {
        "puush".into()
    }
    fn kinds(&self) -> Vec<DataKind> {
        ALL_FILES.to_vec()
    }
    fn category(&self) -> Category {
        Category::Popular
    }
    fn help_url(&self) -> Option<&'static str> {
        Some("https://puush.me/register")
    }
    fn fields(&self) -> Vec<SettingField> {
        vec![
            SettingField::new("api_key", "API Key", Secret).help("From puush.me account settings, or enter email + password below"),
            SettingField::new("email", "Email", Text),
            SettingField::new("password", "Password", Secret),
        ]
    }
    fn is_configured(&self, o: &toml::Table, s: &Secrets) -> bool {
        s.get("puush.api_key").is_some() || has_fields("puush", o, s, &["password"], &["email"])
    }
    fn upload(&self, ctx: &UploadContext, data: &UploadData) -> Result<UploadResult> {
        let api = ctx.api("https://puush.me");
        let mut updated = vec![];
        let (email, pass) = (ctx.opt("email"), ctx.secret("puush", "password").unwrap_or_default());
        let who = [email.as_str(), pass];
        let can_login = !email.trim().is_empty() && !pass.is_empty();
        let mut login = || -> Result<String> {
            let r = ctx.send(Request::post(format!("{api}/api/auth")).multipart(
                Multipart::new().text("e", &ctx.opt("email")).text("p", need(ctx.secret("puush", "password"), "password")?).text("z", "poop"),
            ))?;
            let parts: Vec<&str> = r.body.trim().split(',').collect();
            if parts.len() < 2 || parts[0].parse::<i32>().unwrap_or(-1) < 0 {
                bail!("puush login failed");
            }
            hide_values([parts[1]]);
            log::debug!("puush: signed in");
            updated.push(("puush.api_key".to_string(), parts[1].to_string()));
            updated.push(("puush.login".to_string(), super::login_mark(parts[1], &who)));
            Ok(parts[1].to_string())
        };
        let send = |key: &str| ctx.send(Request::post(format!("{api}/api/up")).multipart(Multipart::new().text("k", key).text("z", "poop").data("f", data)));
        // A key from a login that was changed since is not used any more.
        let cached = ctx.secret("puush", "api_key").filter(|k| !(can_login && super::from_other_login(ctx.secret("puush", "login"), k, &who)));
        let r = match cached {
            Some(k) => {
                let r = send(k)?;
                // -1: the key is not accepted (any more).
                if can_login && r.body.trim().split(',').next() == Some("-1") {
                    log::warn!("puush: the remembered key is not accepted, signing in again");
                    send(&login()?)?
                } else {
                    r
                }
            }
            None => send(&login()?)?,
        };
        let parts: Vec<&str> = r.body.trim().split(',').collect();
        if parts.len() < 2 || parts[0] != "0" {
            bail!("puush upload failed: {}", snippet(&r.body));
        }
        let mut res = UploadResult::with_url("puush", parts[1], &r.body);
        res.updated_secrets = updated;
        // "0,<link>,<id>,<size>"
        res.handle = crate::remote::handle([("id", parts.get(2).map(|s| s.to_string()))]);
        Ok(res)
    }
    fn remote_actions(&self, r: &Remote) -> Vec<RemoteAction> {
        if r.get("id").is_some() { vec![RemoteAction::Delete] } else { vec![] }
    }
    fn remote_action(&self, ctx: &UploadContext, r: &Remote, _: RemoteAction) -> Result<Done> {
        let key = need(ctx.secret("puush", "api_key"), "puush sign-in (upload something first)")?;
        let m = Multipart::new().text("k", key).text("i", r.need("id")?).text("z", "poop");
        let resp = ctx.send(Request::post(format!("{}/api/del", ctx.api("https://puush.me"))).multipart(m))?.error_for_status()?;
        // "0" (and the remaining history) when it is deleted, a negative number when not.
        if resp.body.trim().split([',', '\n']).next().map(str::trim) != Some("0") {
            bail!("puush did not delete it: {}", snippet(&resp.body));
        }
        Ok(Done::Done)
    }
}

// ------------------------------------------------------------------------------ MediaFire

pub struct MediaFire;

/// Failed checks in a row after which an upload stops asking whether its file, which the
/// host has by then, is processed.
const MAX_FAILED_CHECKS: u32 = 5;

/// The pause between two checks.
fn check_pause(secs: u64) -> Duration {
    if cfg!(test) { Duration::from_millis(20) } else { Duration::from_secs(secs) }
}

/// The host has the file but never said that it is processed. Not an error, which would
/// send the file again.
fn unconfirmed(host: &str, url: Option<String>, e: &anyhow::Error) -> UploadResult {
    let mut r = UploadResult { url, host: host.into(), unconfirmed: true, ..Default::default() };
    r.warn("the host did not confirm that the file is processed", e);
    r
}

impl Uploader for MediaFire {
    fn id(&self) -> String {
        "mediafire".into()
    }
    fn name(&self) -> String {
        "MediaFire".into()
    }
    fn kinds(&self) -> Vec<DataKind> {
        ALL_FILES.to_vec()
    }
    fn category(&self) -> Category {
        Category::Cloud
    }
    fn help_url(&self) -> Option<&'static str> {
        Some("https://www.mediafire.com/developers/")
    }
    fn fields(&self) -> Vec<SettingField> {
        vec![
            SettingField::new("app_id", "Application ID", Text).help("Register an application at https://www.mediafire.com/developers/"),
            SettingField::new("api_key", "API Key", Secret),
            SettingField::new("email", "Email", Text),
            SettingField::new("password", "Password", Secret),
            SettingField::new("path", "Folder Path", Text).default("Captare"),
        ]
    }
    fn is_configured(&self, o: &toml::Table, s: &Secrets) -> bool {
        has_fields("mediafire", o, s, &["api_key", "password"], &["app_id", "email"])
    }
    fn upload(&self, ctx: &UploadContext, data: &UploadData) -> Result<UploadResult> {
        let api = format!("{}/api/1.5", ctx.api("https://www.mediafire.com"));
        let session = mediafire_session(ctx, &api)?;
        let path = ctx.opt_or("path", "Captare");
        let up = ctx.send(
            Request::post(format!("{api}/upload/simple.php?session_token={}&response_format=json&path={}", pct(&session), pct(&path)))
                .multipart(Multipart::new().data("Filedata", data)),
        )?;
        let upload_key = json_str(&up.json()?, &["response", "doupload", "key"]).ok_or_else(|| anyhow!("MediaFire upload failed: {}", snippet(&up.body)))?.to_string();
        hide_values([upload_key.as_str()]);
        log::debug!("mediafire: file sent, waiting for it to be processed");
        let start = Instant::now();
        let mut failed = 0;
        loop {
            ctx.check_cancel()?;
            let check = || -> Result<(crate::http::Response, serde_json::Value)> {
                let p = ctx.send(Request::post(format!("{api}/upload/poll_upload.php")).form(&[("session_token", &session), ("key", &upload_key), ("response_format", "json")]))?;
                let v = p.json()?;
                if json_str(&v, &["response", "result"]) == Some("Error") {
                    bail!("MediaFire: {}", json_str(&v, &["response", "message"]).unwrap_or("upload polling failed"));
                }
                Ok((p.error_for_status()?, v))
            };
            let (p, v) = match check() {
                Ok(c) => c,
                Err(e) => {
                    failed += 1;
                    log::debug!("mediafire: check {failed} in a row failed: {e:#}");
                    if failed >= MAX_FAILED_CHECKS {
                        return Ok(unconfirmed("MediaFire", None, &e));
                    }
                    std::thread::sleep(check_pause(1));
                    continue;
                }
            };
            failed = 0;
            if let Some(q) = json_str(&v, &["response", "doupload", "quickkey"]).filter(|q| !q.is_empty()) {
                log::debug!("mediafire: processed after {} ms", start.elapsed().as_millis());
                let mut res = UploadResult::with_url("MediaFire", format!("https://www.mediafire.com/file/{}", pct(q)), &p.body);
                res.handle = crate::remote::handle([("quick_key", Some(q.to_string()))]);
                return Ok(res);
            }
            // `fileerror` is a numeric code once processing failed (empty while running).
            if let Some(e) = v.pointer("/response/doupload/fileerror").map(|e| e.to_string().trim_matches('"').to_string()).filter(|e| !e.is_empty() && e != "null" && e != "0") {
                bail!("MediaFire rejected the file (error {e})");
            }
            if start.elapsed() > Duration::from_secs(120) {
                return Ok(unconfirmed("MediaFire", None, &anyhow!("processing takes too long")));
            }
            std::thread::sleep(check_pause(1));
        }
    }
    fn remote_actions(&self, r: &Remote) -> Vec<RemoteAction> {
        if mediafire_key(r).is_some() { vec![RemoteAction::Delete, RemoteAction::StopSharing] } else { vec![] }
    }
    fn remote_action(&self, ctx: &UploadContext, r: &Remote, a: RemoteAction) -> Result<Done> {
        match a {
            // To the account's trash, where it can be restored.
            RemoteAction::Delete => mediafire_call(ctx, r, "delete", &[])?,
            // Private files open only for the account.
            _ => mediafire_call(ctx, r, "update", &[("privacy", "private")])?,
        }
        Ok(Done::Done)
    }
}

/// A MediaFire session token for the account in the settings.
fn mediafire_session(ctx: &UploadContext, api: &str) -> Result<String> {
    use sha1::Digest;
    let (email, app) = (ctx.opt("email"), ctx.opt("app_id"));
    let pass = need(ctx.secret("mediafire", "password"), "password")?;
    let key = need(ctx.secret("mediafire", "api_key"), "API key")?;
    let sig = hex::encode(sha1::Sha1::digest(format!("{email}{pass}{app}{key}").as_bytes()));
    let r = ctx.send(Request::post(format!("{api}/user/get_session_token.php")).form(&[
        ("email", &email),
        ("password", pass),
        ("application_id", &app),
        ("signature", &sig),
        ("token_version", "1"),
        ("response_format", "json"),
    ]))?;
    let session = json_str(&r.json()?, &["response", "session_token"]).ok_or_else(|| anyhow!("MediaFire login failed: {}", snippet(&r.body)))?.to_string();
    hide_values([session.as_str()]);
    log::debug!("mediafire: signed in");
    Ok(session)
}

/// The quick key of a MediaFire upload: kept in its handle, or the last part of its link.
fn mediafire_key(r: &Remote) -> Option<String> {
    r.get("quick_key").map(str::to_string).or_else(|| {
        let u = r.url.as_deref()?;
        u.strip_prefix("https://www.mediafire.com/file/")?.split('/').next().filter(|k| !k.is_empty() && k.chars().all(|c| c.is_ascii_alphanumeric())).map(str::to_string)
    })
}

/// Run a MediaFire `file/<call>.php` on an upload.
fn mediafire_call(ctx: &UploadContext, r: &Remote, call: &str, extra: &[(&str, &str)]) -> Result<()> {
    let api = format!("{}/api/1.5", ctx.api("https://www.mediafire.com"));
    let key = mediafire_key(r).ok_or_else(|| anyhow!("no MediaFire quick key"))?;
    let session = mediafire_session(ctx, &api)?;
    let mut form = vec![("session_token", session.as_str()), ("quick_key", key.as_str()), ("response_format", "json")];
    form.extend_from_slice(extra);
    let resp = ctx.send(Request::post(format!("{api}/file/{call}.php")).form(&form))?;
    let v = resp.json().unwrap_or_default();
    if json_str(&v, &["response", "result"]) != Some("Success") {
        bail!("MediaFire: {}", json_str(&v, &["response", "message"]).map(str::to_string).unwrap_or_else(|| snippet(&resp.body)));
    }
    Ok(())
}

// ------------------------------------------------------------------------------ Pushbullet

pub struct Pushbullet;

impl Uploader for Pushbullet {
    fn id(&self) -> String {
        "pushbullet".into()
    }
    fn name(&self) -> String {
        "Pushbullet".into()
    }
    fn kinds(&self) -> Vec<DataKind> {
        ALL_FILES.to_vec()
    }
    fn category(&self) -> Category {
        Category::Other
    }
    fn help_url(&self) -> Option<&'static str> {
        Some("https://www.pushbullet.com/#settings/account")
    }
    fn fields(&self) -> Vec<SettingField> {
        vec![
            SettingField::new("token", "Access Token", Secret).help("Settings → Account → Create access token"),
            SettingField::new("device_iden", "Device ID (optional)", Text).help("Empty = push to all devices"),
        ]
    }
    fn is_configured(&self, o: &toml::Table, s: &Secrets) -> bool {
        has_fields("pushbullet", o, s, &["token"], &[])
    }
    fn upload(&self, ctx: &UploadContext, data: &UploadData) -> Result<UploadResult> {
        let api = format!("{}/v2", ctx.api("https://api.pushbullet.com"));
        let token = need(ctx.secret("pushbullet", "token"), "Pushbullet token")?.to_string();
        let req = ctx.send(
            Request::post(format!("{api}/upload-request"))
                .header("Access-Token", token.clone())
                .json(&serde_json::json!({"file_name": data.name(), "file_type": data.mime()})),
        )?;
        let v = req.json()?;
        let upload_url = json_str(&v, &["upload_url"]).ok_or_else(|| anyhow!("Pushbullet: {}", snippet(&req.body)))?.to_string();
        let file_url = json_str(&v, &["file_url"]).ok_or_else(|| anyhow!("Pushbullet returned no file URL"))?.to_string();
        let mut m = Multipart::new();
        if let Some(fields) = v.get("data").and_then(|d| d.as_object()) {
            for (k, val) in fields {
                if let Some(s) = val.as_str() {
                    let n = k.to_ascii_lowercase();
                    if crate::http::is_sensitive_header(k) || n == "policy" || n.contains("signature") {
                        hide_values([s]);
                    }
                    m = m.text(k, s);
                }
            }
        }
        let up = ctx.send(Request::post(upload_url).multipart(m.data("file", data)))?;
        if !up.is_success() {
            bail!("Pushbullet upload failed (HTTP {})", up.status);
        }
        let mut push = serde_json::json!({"type": "file", "file_name": data.name(), "file_type": data.mime(), "file_url": file_url, "body": "Sent with Captare"});
        let dev = ctx.opt("device_iden");
        if !dev.trim().is_empty() {
            push["device_iden"] = dev.trim().into();
        }
        let p = ctx.send(Request::post(format!("{api}/pushes")).header("Access-Token", token).json(&push))?;
        if !p.is_success() {
            bail!("Pushbullet push failed: {}", snippet(&p.body));
        }
        Ok(UploadResult::with_url("Pushbullet", file_url, &p.body))
    }
}

// ------------------------------------------------------------------------------ SendSpace

pub struct SendSpace;

impl Uploader for SendSpace {
    fn id(&self) -> String {
        "sendspace".into()
    }
    fn name(&self) -> String {
        "SendSpace".into()
    }
    fn kinds(&self) -> Vec<DataKind> {
        ALL_FILES.to_vec()
    }
    fn category(&self) -> Category {
        Category::Other
    }
    fn help_url(&self) -> Option<&'static str> {
        Some("https://www.sendspace.com/dev_apikeys.html")
    }
    fn fields(&self) -> Vec<SettingField> {
        vec![SettingField::new("api_key", "API Key", Secret).help("Get one at https://www.sendspace.com/dev_apikeys.html (anonymous uploads)")]
    }
    fn is_configured(&self, o: &toml::Table, s: &Secrets) -> bool {
        has_fields("sendspace", o, s, &["api_key"], &[])
    }
    fn upload(&self, ctx: &UploadContext, data: &UploadData) -> Result<UploadResult> {
        let key = need(ctx.secret("sendspace", "api_key"), "SendSpace API key")?;
        let api = ctx.api("https://api.sendspace.com");
        let info = ctx.send(Request::get(format!("{api}/rest/?method=anonymous.uploadGetInfo&api_key={}&api_version=1.0", pct(key))))?;
        let x = |p: &str| crate::syntax::xml_path(&info.body, p).ok();
        let url = x("//upload/@url").ok_or_else(|| anyhow!("SendSpace: {}", x("//error/@text").unwrap_or_else(|| snippet(&info.body))))?;
        let m = Multipart::new()
            .text("MAX_FILE_SIZE", &x("//upload/@max_file_size").unwrap_or_default())
            .text("UPLOAD_IDENTIFIER", &x("//upload/@upload_identifier").unwrap_or_default())
            .text("extra_info", &x("//upload/@extra_info").unwrap_or_default())
            .data("userfile", data);
        let r = ctx.send(Request::post(https(&url)).multipart(m))?;
        let dl = crate::syntax::xml_path(&r.body, "//download_url").map_err(|_| anyhow!("SendSpace upload failed: {}", snippet(&r.body)))?;
        let mut res = UploadResult::with_url("SendSpace", dl, &r.body);
        res.deletion_url = crate::syntax::xml_path(&r.body, "//delete_url").ok();
        Ok(res)
    }
}

// ------------------------------------------------------------------------------ Lambda

pub struct Lambda;

impl Uploader for Lambda {
    fn id(&self) -> String {
        "lambda".into()
    }
    fn name(&self) -> String {
        "Lambda".into()
    }
    fn kinds(&self) -> Vec<DataKind> {
        ALL_FILES.to_vec()
    }
    fn fields(&self) -> Vec<SettingField> {
        vec![
            SettingField::new("api_key", "API Key", Secret),
            SettingField::new("url", "Domain", Choice(vec!["https://lbda.net/".into(), "https://lambda.sx/".into()])).default("https://lbda.net/"),
        ]
    }
    fn is_configured(&self, o: &toml::Table, s: &Secrets) -> bool {
        has_fields("lambda", o, s, &["api_key"], &[])
    }
    fn upload(&self, ctx: &UploadContext, data: &UploadData) -> Result<UploadResult> {
        let m = Multipart::new().text("api_key", need(ctx.secret("lambda", "api_key"), "Lambda API key")?).data("file", data);
        let r = ctx.send(Request::new(Method::PUT, format!("{}/api/upload", ctx.api("https://lbda.net"))).multipart(m))?;
        let v = r.json()?;
        let path = json_str(&v, &["url"]).ok_or_else(|| anyhow!("Lambda: {}", v.get("errors").map(|e| e.to_string()).unwrap_or_else(|| snippet(&r.body))))?;
        Ok(UploadResult::with_url("Lambda", format!("{}/{}", base(&ctx.opt_or("url", "https://lbda.net/")), path.trim_start_matches('/')), &r.body))
    }
}

// ------------------------------------------------------------------------------ img.fish

pub struct ImgFish;

impl Uploader for ImgFish {
    fn id(&self) -> String {
        "imgfish".into()
    }
    fn name(&self) -> String {
        "img.fish".into()
    }
    fn kinds(&self) -> Vec<DataKind> {
        ALL_FILES.to_vec()
    }
    fn fields(&self) -> Vec<SettingField> {
        vec![
            SettingField::new("api_key", "API Key (optional)", Secret),
            crate::anonymous_field("Uploads leave the API key out, so they aren't tied to your account."),
            SettingField::new("length", "File ID Length (8-32)", Number).default("8"),
        ]
    }
    fn upload(&self, ctx: &UploadContext, data: &UploadData) -> Result<UploadResult> {
        let len: u32 = ctx.opt_or("length", "8").trim().parse().unwrap_or(8).clamp(8, 32);
        let mut req = Request::post(format!("{}/up", ctx.api("https://img.fish")))
            .header("Accept", "application/json")
            .multipart(Multipart::new().text("length", &len.to_string()).data("file", data));
        if let Some(k) = ctx.account_secret("imgfish", "api_key") {
            req = req.header("x-api-key", k);
        }
        let r = ctx.send(req)?;
        let v = r.json()?;
        if let Some(e) = json_str(&v, &["error"]) {
            bail!("img.fish: {e}");
        }
        let mut res = UploadResult::with_url("img.fish", json_str(&v, &["link"]).ok_or_else(|| anyhow!("img.fish returned no link"))?, &r.body);
        res.deletion_url = json_str(&v, &["destroy"]).map(str::to_string);
        Ok(res)
    }
}

// ------------------------------------------------------------------------------ Streamable

pub struct Streamable;

impl Uploader for Streamable {
    fn id(&self) -> String {
        "streamable".into()
    }
    fn name(&self) -> String {
        "Streamable".into()
    }
    fn kinds(&self) -> Vec<DataKind> {
        vec![DataKind::File]
    }
    fn category(&self) -> Category {
        Category::Popular
    }
    fn fields(&self) -> Vec<SettingField> {
        vec![
            SettingField::new("email", "Email", Text),
            SettingField::new("password", "Password", Secret),
            SettingField::new("direct", "Direct MP4 Link", Bool).default("false"),
        ]
    }
    fn is_configured(&self, o: &toml::Table, s: &Secrets) -> bool {
        has_fields("streamable", o, s, &["password"], &["email"])
    }
    fn upload(&self, ctx: &UploadContext, data: &UploadData) -> Result<UploadResult> {
        use base64::Engine;
        let api = ctx.api("https://api.streamable.com");
        let auth = format!(
            "Basic {}",
            base64::engine::general_purpose::STANDARD.encode(format!("{}:{}", ctx.opt("email"), need(ctx.secret("streamable", "password"), "password")?))
        );
        let r = ctx.send(Request::post(format!("{api}/upload")).header("Authorization", auth.clone()).multipart(Multipart::new().data("file", data)))?;
        let code = json_str(&r.json()?, &["shortcode"]).ok_or_else(|| anyhow!("Streamable: {}", snippet(&r.body)))?.to_string();
        log::debug!("streamable: file sent, waiting for it to be processed");
        let start = Instant::now();
        let link = format!("https://streamable.com/{code}");
        let mut failed = 0;
        loop {
            ctx.check_cancel()?;
            let check = || -> Result<(crate::http::Response, serde_json::Value)> {
                let s = ctx.send(Request::get(format!("{api}/videos/{}", pct(&code))).header("Authorization", auth.clone()))?.error_for_status()?;
                let v = s.json()?;
                Ok((s, v))
            };
            let (s, v) = match check() {
                Ok(c) => c,
                Err(e) => {
                    failed += 1;
                    log::debug!("streamable: check {failed} in a row failed: {e:#}");
                    if failed >= MAX_FAILED_CHECKS {
                        return Ok(unconfirmed("Streamable", Some(link), &e));
                    }
                    std::thread::sleep(check_pause(2));
                    continue;
                }
            };
            failed = 0;
            match v.get("status").and_then(|x| x.as_i64()).unwrap_or(0) {
                2 => {
                    log::debug!("streamable: processed after {} ms", start.elapsed().as_millis());
                    let direct = v.pointer("/files/mp4/url").and_then(|u| u.as_str()).filter(|_| ctx.opt_bool("direct", false));
                    let url = direct.or(json_str(&v, &["url"])).map(https).unwrap_or(link);
                    return Ok(UploadResult::with_url("Streamable", url, &s.body));
                }
                n if n > 2 => bail!("Streamable: {}", json_str(&v, &["message"]).unwrap_or("processing failed")),
                _ => {}
            }
            if start.elapsed() > Duration::from_secs(600) {
                return Ok(unconfirmed("Streamable", Some(link), &anyhow!("processing takes too long")));
            }
            if let Some(p) = v.get("percent").and_then(|x| x.as_u64()) {
                log::trace!("streamable: {p}% processed");
                (ctx.progress)(p, 100);
            }
            std::thread::sleep(check_pause(2));
        }
    }
}

// ------------------------------------------------------------------------------ s-ul.eu

pub struct Sul;

impl Uploader for Sul {
    fn id(&self) -> String {
        "sul".into()
    }
    fn name(&self) -> String {
        "s-ul.eu".into()
    }
    fn kinds(&self) -> Vec<DataKind> {
        ALL_FILES.to_vec()
    }
    fn fields(&self) -> Vec<SettingField> {
        vec![SettingField::new("api_key", "API Key", Secret).help("From https://s-ul.eu account settings")]
    }
    fn is_configured(&self, o: &toml::Table, s: &Secrets) -> bool {
        has_fields("sul", o, s, &["api_key"], &[])
    }
    fn upload(&self, ctx: &UploadContext, data: &UploadData) -> Result<UploadResult> {
        let key = need(ctx.secret("sul", "api_key"), "s-ul API key")?.to_string();
        let api = ctx.api("https://s-ul.eu");
        let m = Multipart::new().text("wizard", "true").text("key", &key).text("client", "captare").data("file", data);
        let r = ctx.send(Request::post(format!("{api}/api/v1/upload")).multipart(m))?;
        let v = r.json()?;
        if let Some(e) = json_str(&v, &["error"]).filter(|e| !e.is_empty()) {
            bail!("s-ul: {e}");
        }
        let (proto, domain, file, ext) = (
            json_str(&v, &["protocol"]).unwrap_or("https://"),
            json_str(&v, &["domain"]).ok_or_else(|| anyhow!("s-ul returned no domain"))?,
            json_str(&v, &["filename"]).unwrap_or_default(),
            json_str(&v, &["extension"]).unwrap_or_default(),
        );
        let proto = if proto.starts_with("http://") { "https://" } else { proto };
        let mut res = UploadResult::with_url("s-ul.eu", format!("{proto}{domain}/{file}{ext}"), &r.body);
        // Its delete page takes the account's API key, which must not be kept in History:
        // the page is put together from the settings when it is asked for.
        res.handle = crate::remote::handle([("file", Some(file.to_string()))]);
        Ok(res)
    }
    fn remote_actions(&self, r: &Remote) -> Vec<RemoteAction> {
        if sul_file(r).is_some() { vec![RemoteAction::Delete] } else { vec![] }
    }
    fn remote_action(&self, ctx: &UploadContext, r: &Remote, _: RemoteAction) -> Result<Done> {
        let key = need(ctx.secret("sul", "api_key"), "s-ul API key")?;
        let file = sul_file(r).ok_or_else(|| anyhow!("no s-ul file name"))?;
        // No documented way to delete without the page: it opens in the browser.
        Ok(Done::Open(format!("https://s-ul.eu/delete.php?key={}&file={}", pct(key), pct(&file))))
    }
}

/// The s-ul file name: kept in the handle, or (older entries) in the stored delete page link.
fn sul_file(r: &Remote) -> Option<String> {
    if let Some(f) = r.get("file") {
        return Some(f.to_string());
    }
    let d = url::Url::parse(r.deletion_url.as_deref()?).ok()?;
    d.query_pairs().find(|(k, _)| k == "file").map(|(_, v)| v.into_owned()).filter(|v| !v.is_empty())
}

// ------------------------------------------------------------------------------ transfer.sh

pub struct TransferSh;

impl Uploader for TransferSh {
    fn id(&self) -> String {
        "transfersh".into()
    }
    fn name(&self) -> String {
        "transfer.sh".into()
    }
    fn kinds(&self) -> Vec<DataKind> {
        ALL_FILES.to_vec()
    }
    fn category(&self) -> Category {
        Category::SelfHosted
    }
    fn fields(&self) -> Vec<SettingField> {
        vec![
            SettingField::new("url", "Server", Text).default("https://transfer.sh").help("The public transfer.sh service is often unavailable; self-hosted instances work the same."),
            SettingField::new("max_days", "Expire After Days (optional)", Number),
            SettingField::new("max_downloads", "Max Downloads (optional)", Number),
        ]
    }
    fn upload(&self, ctx: &UploadContext, data: &UploadData) -> Result<UploadResult> {
        let server = base(&ctx.opt_or("url", "https://transfer.sh"));
        let mut req = Request::put(format!("{server}/{}", pct(data.name()))).header("Content-Type", data.mime().to_string()).body(data.as_body());
        for (opt, header) in [("max_days", "Max-Days"), ("max_downloads", "Max-Downloads")] {
            if let Ok(n) = ctx.opt(opt).trim().parse::<u32>() {
                req = req.header(header, n.to_string());
            } else if !ctx.opt(opt).trim().is_empty() {
                log::warn!("transfersh: {opt} is not a number, ignored");
            }
        }
        let r = ctx.send(req)?;
        let mut res = super::plain_url("transfer.sh", r.clone())?;
        res.deletion_url = r.header("x-url-delete").map(str::to_string);
        Ok(res)
    }
    fn remote_actions(&self, r: &Remote) -> Vec<RemoteAction> {
        if r.deletion_url.as_deref().is_some_and(|d| d.starts_with("https://") || d.starts_with("http://")) { vec![RemoteAction::Delete] } else { vec![] }
    }
    fn remote_action(&self, ctx: &UploadContext, r: &Remote, _: RemoteAction) -> Result<Done> {
        // The deletion link holds the upload's own token; DELETE on it removes the file.
        let d = r.deletion_url.as_deref().ok_or_else(|| anyhow!("no deletion link"))?;
        ok_or_gone("transfer.sh", &ctx.send(Request::delete(d))?, true)?;
        Ok(Done::Done)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mock::{serve, Env, Reply};
    use std::sync::Arc;

    fn png() -> UploadData {
        UploadData::Bytes { data: Arc::new(b"PNG".to_vec()), name: "a.png".into(), mime: "image/png".into() }
    }

    #[test]
    fn puush_login_then_upload() {
        let (base, rx) = serve(2, |r| if r.path == "/api/auth" { Reply::ok("1,APIKEY,0,0") } else { Reply::ok("0,https://puu.sh/abc.png,123,0") });
        let mut env = Env::new();
        env.options.insert("api_base".into(), base.into());
        env.options.insert("email".into(), "a@b.c".into());
        env.secrets.set("puush.password", "pw");
        let r = Puush.upload(&env.ctx(), &png()).unwrap();
        assert_eq!(r.url.as_deref(), Some("https://puu.sh/abc.png"));
        assert_eq!(r.updated_secrets[0], ("puush.api_key".to_string(), "APIKEY".to_string()));
        rx.recv().unwrap();
        let up = rx.recv().unwrap();
        let ct = up.header("content-type").unwrap().to_string();
        let parts = crate::multipart::parse(&up.body, ct.split("boundary=").nth(1).unwrap());
        assert!(parts.iter().any(|p| p.0 == "k" && p.3 == b"APIKEY"));
    }

    #[test]
    fn flickr_signed_upload() {
        let (base, rx) = serve(1, |_| Reply::ok(r#"<?xml version="1.0"?><rsp stat="ok"><photoid>987</photoid></rsp>"#));
        let mut env = Env::new();
        env.options.insert("api_base".into(), base.into());
        for (k, v) in [("flickr.client_id", "ck"), ("flickr.client_secret", "cs"), ("flickr.oauth_token", "t"), ("flickr.oauth_token_secret", "ts"), ("flickr.user_nsid", "1@N0")] {
            env.secrets.set(k, v);
        }
        let r = Flickr.upload(&env.ctx(), &png()).unwrap();
        assert_eq!(r.url.as_deref(), Some("https://www.flickr.com/photos/1%40N0/987"));
        let req = rx.recv().unwrap();
        let a = req.header("authorization").unwrap();
        assert!(a.starts_with("OAuth ") && a.contains("oauth_signature=") && a.contains("oauth_token=\"t\""));
    }

    #[test]
    fn streamable_polls() {
        let (base, _rx) = serve(3, |r| match r.path.as_str() {
            "/upload" => Reply::ok(r#"{"shortcode":"xyz"}"#),
            _ => Reply::ok(r#"{"status":2,"url":"streamable.com/xyz","files":{"mp4":{"url":"//cdn.streamable.com/video/mp4/xyz.mp4"}}}"#),
        });
        let mut env = Env::new();
        env.options.insert("api_base".into(), base.into());
        env.options.insert("email".into(), "e".into());
        env.options.insert("direct".into(), true.into());
        env.secrets.set("streamable.password", "p");
        let vid = UploadData::Bytes { data: Arc::new(vec![0; 8]), name: "v.mp4".into(), mime: "video/mp4".into() };
        let r = Streamable.upload(&env.ctx(), &vid).unwrap();
        assert_eq!(r.url.as_deref(), Some("https://cdn.streamable.com/video/mp4/xyz.mp4"));
    }

    #[test]
    fn sendspace_two_step() {
        let me = Arc::new(std::sync::Mutex::new(String::new()));
        let me2 = me.clone();
        let (base, _rx) = serve(2, move |r| {
            if r.path.starts_with("/rest/") {
                let b = me2.lock().unwrap().clone();
                Reply::ok(&format!(r#"<result method="anonymous.uploadGetInfo" status="ok"><upload url="{b}/up" max_file_size="1" upload_identifier="ID" extra_info="X"/></result>"#))
            } else {
                Reply::ok("<upload_done><status>ok</status><download_url>https://www.sendspace.com/file/abc</download_url><delete_url>https://www.sendspace.com/delete/abc</delete_url></upload_done>")
            }
        });
        *me.lock().unwrap() = base.clone();
        let mut env = Env::new();
        env.options.insert("api_base".into(), base.into());
        env.secrets.set("sendspace.api_key", "K");
        let r = SendSpace.upload(&env.ctx(), &png()).unwrap();
        assert_eq!(r.url.as_deref(), Some("https://www.sendspace.com/file/abc"));
        assert_eq!(r.deletion_url.as_deref(), Some("https://www.sendspace.com/delete/abc"));
    }
}
