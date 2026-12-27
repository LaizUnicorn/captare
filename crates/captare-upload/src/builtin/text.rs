//! Text / paste services.

use anyhow::{anyhow, bail, Result};
use captare_core::config::Secrets;

use super::{base, json_str, need, plain_url};
use crate::http::{snippet, Body, Request};
use crate::FieldKind::*;
use crate::oauth::{self, Flow};
use crate::remote::{handle, ok_or_gone, Done, Remote, RemoteAction};
use crate::{has_fields, Category, DataKind, SettingField, UploadContext, UploadData, UploadResult, Uploader};

fn text_of(data: &UploadData) -> Result<String> {
    let t = data.text()?;
    if t.is_empty() {
        bail!("text is empty");
    }
    Ok(t)
}

// ------------------------------------------------------------------------------ GitHub Gist

pub struct Gist;

impl Uploader for Gist {
    fn id(&self) -> String {
        "gist".into()
    }
    fn name(&self) -> String {
        "GitHub Gist".into()
    }
    fn kinds(&self) -> Vec<DataKind> {
        vec![DataKind::Text]
    }
    fn fields(&self) -> Vec<SettingField> {
        vec![
            SettingField::new("client_id", "OAuth Client ID (for Sign in)", Secret)
                .help("GitHub → Settings → Developer settings → OAuth Apps → New, callback URL http://127.0.0.1:41785/callback. Or skip sign-in and paste a token below."),
            SettingField::new("client_secret", "OAuth Client Secret", Secret),
            SettingField::new("sign_in", "Account", OAuthSignIn),
            SettingField::new("token", "Personal Access Token (alternative)", Secret).help("Fine-grained token with the \"Gists: write\" permission."),
            SettingField::new("public", "Public Gist", Bool).default("false"),
            SettingField::new("raw_url", "Return Raw URL", Bool).default("false"),
            SettingField::new("api_url", "API URL (GitHub Enterprise)", Text).default("https://api.github.com"),
        ]
    }
    fn is_configured(&self, o: &toml::Table, s: &Secrets) -> bool {
        has_fields("gist", o, s, &["token"], &[]) || has_fields("gist", o, s, &["access_token"], &[])
    }
    fn category(&self) -> Category {
        Category::Paste
    }
    fn oauth(&self) -> Option<Flow> {
        Some(Flow::OAuth2(&oauth::GITHUB))
    }
    fn upload(&self, ctx: &UploadContext, data: &UploadData) -> Result<UploadResult> {
        let token = ctx.secret("gist", "access_token").or(ctx.secret("gist", "token")).ok_or_else(|| anyhow!("sign in to GitHub or enter a token"))?;
        log::debug!("gist: using the {}", if ctx.secret("gist", "access_token").is_some() { "GitHub sign-in" } else { "token from the settings" });
        let name = data.name().to_string();
        let body = serde_json::json!({
            "description": "Uploaded with Captare",
            "public": ctx.opt_bool("public", false),
            "files": { name.clone(): { "content": text_of(data)? } }
        });
        let api = base(&ctx.opt_or("api_url", "https://api.github.com"));
        let resp = ctx.send(
            Request::post(format!("{api}/gists"))
                .header("Authorization", format!("Bearer {token}"))
                .header("Accept", "application/vnd.github+json")
                .header("X-GitHub-Api-Version", "2022-11-28")
                .json(&body),
        )?;
        let v = resp.json()?;
        if !resp.is_success() {
            bail!("GitHub: {}", json_str(&v, &["message"]).map(str::to_string).unwrap_or_else(|| snippet(&resp.body)));
        }
        let url = if ctx.opt_bool("raw_url", false) {
            v.pointer("/files").and_then(|f| f.as_object()).and_then(|m| m.values().next()).and_then(|f| f.get("raw_url")).and_then(|u| u.as_str())
        } else {
            json_str(&v, &["html_url"])
        }
        .ok_or_else(|| anyhow!("GitHub response has no URL"))?;
        let mut r = UploadResult::with_url("GitHub Gist", url, &resp.body);
        r.handle = handle([("id", json_str(&v, &["id"]).map(str::to_string))]);
        Ok(r)
    }
    fn remote_actions(&self, r: &Remote) -> Vec<RemoteAction> {
        if gist_id(r).is_some() { vec![RemoteAction::Delete] } else { vec![] }
    }
    fn remote_action(&self, ctx: &UploadContext, r: &Remote, _: RemoteAction) -> Result<Done> {
        let token = ctx.secret("gist", "access_token").or(ctx.secret("gist", "token")).ok_or_else(|| anyhow!("sign in to GitHub or enter a token"))?;
        let id = gist_id(r).ok_or_else(|| anyhow!("no gist id"))?;
        let api = base(&ctx.opt_or("api_url", "https://api.github.com"));
        let resp = ctx.send(
            Request::delete(format!("{api}/gists/{}", crate::http::pct(&id)))
                .header("Authorization", format!("Bearer {token}"))
                .header("Accept", "application/vnd.github+json")
                .header("X-GitHub-Api-Version", "2022-11-28"),
        )?;
        ok_or_gone("GitHub", &resp, true)?;
        Ok(Done::Done)
    }
}

// ------------------------------------------------------------------------------ Pastebin

pub struct Pastebin;

impl Uploader for Pastebin {
    fn category(&self) -> crate::Category {
        crate::Category::Paste
    }
    fn id(&self) -> String {
        "pastebin".into()
    }
    fn name(&self) -> String {
        "Pastebin".into()
    }
    fn kinds(&self) -> Vec<DataKind> {
        vec![DataKind::Text]
    }
    fn fields(&self) -> Vec<SettingField> {
        vec![
            SettingField::new("dev_key", "Developer API Key", Secret).help("From https://pastebin.com/doc_api"),
            SettingField::new("username", "Username (optional)", Text).help("Log in to paste into your account"),
            SettingField::new("password", "Password", Secret),
            SettingField::new("user_key", "User Key (filled in automatically after login)", Secret),
            crate::anonymous_field("Pastes as a guest: only the developer key is sent. A guest can't make private pastes or delete them from History."),
            SettingField::new("raw", "Return Raw Link", Bool).default("false"),
            SettingField::new("privacy", "Visibility", Choice(vec!["public".into(), "unlisted".into(), "private".into()])).default("unlisted"),
            SettingField::new("expire", "Expiration", Choice(["N", "10M", "1H", "1D", "1W", "2W", "1M", "6M", "1Y"].map(String::from).to_vec())).default("N"),
            SettingField::new("format", "Syntax Highlighting", Text).default("text"),
        ]
    }
    fn is_configured(&self, o: &toml::Table, s: &Secrets) -> bool {
        has_fields("pastebin", o, s, &["dev_key"], &[])
    }
    fn upload(&self, ctx: &UploadContext, data: &UploadData) -> Result<UploadResult> {
        let dev = need(ctx.secret("pastebin", "dev_key"), "Pastebin developer key")?;
        let privacy = match ctx.opt_or("privacy", "unlisted").as_str() {
            "public" => "0",
            "private" => "2",
            _ => "1",
        };
        // Not sent as unlisted instead: that is less private than asked for.
        if privacy == "2" && ctx.anonymous() {
            bail!("Pastebin: private pastes need an account; choose another visibility or turn off Upload Anonymously");
        }
        let text = text_of(data)?;
        let expire = ctx.opt_or("expire", "N");
        let format = ctx.opt_or("format", "text");
        let name = data.name().to_string();
        let fields = vec![
            ("api_dev_key", dev),
            ("api_option", "paste"),
            ("api_paste_code", text.as_str()),
            ("api_paste_name", name.as_str()),
            ("api_paste_private", privacy),
            ("api_paste_expire_date", expire.as_str()),
            ("api_paste_format", format.as_str()),
        ];
        let api = ctx.api("https://pastebin.com");
        let mut updated = vec![];
        let user = ctx.opt("username");
        let pw = ctx.secret("pastebin", "password").unwrap_or_default();
        let who = [user.as_str(), pw];
        let can_login = !ctx.anonymous() && !user.trim().is_empty() && !pw.is_empty();
        let mut login = || -> Result<String> {
            let r = ctx.send(Request::post(format!("{api}/api/api_login.php")).form(&[("api_dev_key", dev), ("api_user_name", &user), ("api_user_password", pw)]))?;
            if r.body.starts_with("Bad API request") || !r.is_success() {
                bail!("Pastebin login: {}", snippet(&r.body));
            }
            let key = r.body.trim().to_string();
            captare_core::logs::hide_values([key.as_str()]);
            log::debug!("pastebin: signed in as {user}");
            updated.push(("pastebin.user_key".to_string(), key.clone()));
            updated.push(("pastebin.login".to_string(), super::login_mark(&key, &who)));
            Ok(key)
        };
        let post = |user_key: Option<&str>| {
            let mut f = fields.clone();
            f.extend(user_key.map(|k| ("api_user_key", k)));
            ctx.send(Request::post(format!("{api}/api/api_post.php")).form(&f))
        };
        // A key from a login that was changed since is not used any more.
        let cached = ctx.account_secret("pastebin", "user_key").filter(|k| !(can_login && super::from_other_login(ctx.secret("pastebin", "login"), k, &who)));
        let mut signed_in = true;
        let resp = match cached {
            Some(k) => {
                let r = post(Some(k))?;
                // "Bad API request, invalid or expired api_user_key"
                if can_login && r.body.starts_with("Bad API request") && r.body.contains("api_user_key") {
                    log::warn!("pastebin: the remembered session is not accepted, signing in again");
                    post(Some(&login()?))?
                } else {
                    r
                }
            }
            None if can_login => post(Some(&login()?))?,
            None => {
                log::debug!("pastebin: no account, pasting as a guest");
                signed_in = false;
                post(None)?
            }
        };
        if resp.body.starts_with("Bad API request") {
            bail!("Pastebin: {}", snippet(&resp.body));
        }
        let mut r = plain_url("Pastebin", resp)?;
        // Only an account's own pastes can be deleted (guest pastes cannot).
        if signed_in {
            r.handle = handle([("key", paste_id(r.url.as_deref())), ("account", Some("1".into()))]);
        }
        if ctx.opt_bool("raw", false)
            && let Some(id) = r.url.as_deref().and_then(|u| u.rsplit('/').next()).map(str::to_string)
        {
            r.url = Some(format!("https://pastebin.com/raw/{id}"));
        }
        r.updated_secrets = updated;
        Ok(r)
    }
    fn remote_actions(&self, r: &Remote) -> Vec<RemoteAction> {
        if r.get("account").is_some() && r.get("key").is_some() { vec![RemoteAction::Delete] } else { vec![] }
    }
    fn remote_action(&self, ctx: &UploadContext, r: &Remote, _: RemoteAction) -> Result<Done> {
        let dev = need(ctx.secret("pastebin", "dev_key"), "Pastebin developer key")?;
        let user_key = need(ctx.secret("pastebin", "user_key"), "Pastebin sign-in (paste something first)")?;
        let resp = ctx.send(Request::post(format!("{}/api/api_post.php", ctx.api("https://pastebin.com"))).form(&[
            ("api_dev_key", dev),
            ("api_user_key", user_key),
            ("api_paste_key", r.need("key")?),
            ("api_option", "delete"),
        ]))?;
        if resp.body.starts_with("Bad API request") || !resp.is_success() {
            bail!("Pastebin: {}", snippet(&resp.body));
        }
        Ok(Done::Done)
    }
}

/// A gist's id: kept in the handle, or (older entries) the last part of its page link
/// `https://gist.github.com/<user>/<id>`.
fn gist_id(r: &Remote) -> Option<String> {
    if let Some(id) = r.get("id") {
        return Some(id.to_string());
    }
    let u = url::Url::parse(r.url.as_deref()?).ok()?;
    if u.host_str() != Some("gist.github.com") {
        return None;
    }
    let id = u.path().trim_matches('/').rsplit('/').next()?.to_string();
    (!id.is_empty() && id.chars().all(|c| c.is_ascii_hexdigit())).then_some(id)
}

/// The last part of a link's path, without an extension (`https://paste.rs/Ab1.txt` → `Ab1`).
fn paste_id(u: Option<&str>) -> Option<String> {
    let seg = super::hosts::last_segment(u?)?;
    let id = seg.split('.').next().unwrap_or(&seg).to_string();
    (!id.is_empty() && id.chars().all(|c| c.is_ascii_alphanumeric())).then_some(id)
}

// ------------------------------------------------------------------------------ paste.rs

pub struct PasteRs;

impl Uploader for PasteRs {
    fn category(&self) -> crate::Category {
        crate::Category::Paste
    }
    fn id(&self) -> String {
        "paste_rs".into()
    }
    fn name(&self) -> String {
        "paste.rs".into()
    }
    fn kinds(&self) -> Vec<DataKind> {
        vec![DataKind::Text]
    }
    fn upload(&self, ctx: &UploadContext, data: &UploadData) -> Result<UploadResult> {
        let resp = ctx.send(
            Request::post(format!("{}/", ctx.api("https://paste.rs")))
                .header("Content-Type", "text/plain; charset=utf-8")
                .body(Body::Bytes(text_of(data)?.into_bytes())),
        )?;
        if resp.status == 206 {
            bail!("paste.rs: text exceeds the size limit");
        }
        plain_url("paste.rs", resp)
    }
    fn remote_actions(&self, r: &Remote) -> Vec<RemoteAction> {
        if paste_id(r.url.as_deref()).is_some() { vec![RemoteAction::Delete] } else { vec![] }
    }
    fn remote_action(&self, ctx: &UploadContext, r: &Remote, _: RemoteAction) -> Result<Done> {
        let id = paste_id(r.url.as_deref()).ok_or_else(|| anyhow!("no paste id"))?;
        ok_or_gone("paste.rs", &ctx.send(Request::delete(format!("{}/{id}", ctx.api("https://paste.rs"))))?, true)?;
        Ok(Done::Done)
    }
}

// ------------------------------------------------------------------------------ dpaste.org

pub struct Dpaste;

impl Uploader for Dpaste {
    fn category(&self) -> crate::Category {
        crate::Category::Paste
    }
    fn id(&self) -> String {
        "dpaste".into()
    }
    fn name(&self) -> String {
        "dpaste.org".into()
    }
    fn kinds(&self) -> Vec<DataKind> {
        vec![DataKind::Text]
    }
    fn fields(&self) -> Vec<SettingField> {
        vec![
            SettingField::new("lexer", "Syntax", Text).default("_text"),
            SettingField::new("expires", "Expires (seconds, or \"onetime\"/\"never\")", Text).default("604800"),
        ]
    }
    fn upload(&self, ctx: &UploadContext, data: &UploadData) -> Result<UploadResult> {
        let text = text_of(data)?;
        let lexer = ctx.opt_or("lexer", "_text");
        let expires = ctx.opt_or("expires", "604800");
        let resp = ctx.send(Request::post(format!("{}/api/", ctx.api("https://dpaste.org"))).form(&[
            ("content", &text),
            ("lexer", &lexer),
            ("expires", &expires),
            ("format", "url"),
        ]))?;
        plain_url("dpaste", resp)
    }
}

// ------------------------------------------------------------------------------ Hastebin

pub struct Hastebin;

impl Uploader for Hastebin {
    fn category(&self) -> crate::Category {
        crate::Category::Paste
    }
    fn id(&self) -> String {
        "hastebin".into()
    }
    fn name(&self) -> String {
        "Hastebin-compatible".into()
    }
    fn kinds(&self) -> Vec<DataKind> {
        vec![DataKind::Text]
    }
    fn fields(&self) -> Vec<SettingField> {
        vec![
            SettingField::new("url", "Server URL", Text).help("e.g. https://hastebin.example - documents are POSTed to /documents."),
            SettingField::new("token", "Bearer Token (optional)", Secret),
            SettingField::new("raw", "Return Raw URL", Bool).default("false"),
        ]
    }
    fn is_configured(&self, o: &toml::Table, s: &Secrets) -> bool {
        has_fields("hastebin", o, s, &[], &["url"])
    }
    fn upload(&self, ctx: &UploadContext, data: &UploadData) -> Result<UploadResult> {
        let server = base(&ctx.opt("url"));
        let mut req = Request::post(format!("{server}/documents"))
            .header("Content-Type", "text/plain; charset=utf-8")
            .body(Body::Bytes(text_of(data)?.into_bytes()));
        if let Some(t) = ctx.secret("hastebin", "token") {
            req = req.header("Authorization", format!("Bearer {t}"));
        }
        let resp = ctx.send(req)?.error_for_status()?;
        let v = resp.json()?;
        let key = json_str(&v, &["key"]).ok_or_else(|| anyhow!("Hastebin response has no key"))?;
        if !key.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
            bail!("Hastebin returned an invalid key");
        }
        let url = if ctx.opt_bool("raw", false) { format!("{server}/raw/{key}") } else { format!("{server}/{key}") };
        Ok(UploadResult::with_url("Hastebin", url, &resp.body))
    }
}

// ------------------------------------------------------------------------------ Paste2

pub struct Paste2;

impl Uploader for Paste2 {
    fn id(&self) -> String {
        "paste2".into()
    }
    fn name(&self) -> String {
        "Paste2".into()
    }
    fn kinds(&self) -> Vec<DataKind> {
        vec![DataKind::Text]
    }
    fn category(&self) -> Category {
        Category::Paste
    }
    fn fields(&self) -> Vec<SettingField> {
        vec![SettingField::new("lang", "Language", Text).default("text"), SettingField::new("description", "Description", Text)]
    }
    fn upload(&self, ctx: &UploadContext, data: &UploadData) -> Result<UploadResult> {
        let text = text_of(data)?;
        let resp = ctx.send(Request::post(format!("{}/", ctx.api("https://paste2.org"))).form(&[
            ("code", text.as_str()),
            ("lang", &ctx.opt_or("lang", "text")),
            ("description", &ctx.opt("description")),
            ("parent", ""),
        ]))?;
        if !resp.is_success() || resp.url.trim_end_matches('/').ends_with("paste2.org") {
            bail!("Paste2 did not create a paste (HTTP {})", resp.status);
        }
        Ok(UploadResult::with_url("Paste2", resp.url.clone(), &resp.body))
    }
}

// ------------------------------------------------------------------------------ Slexy

pub struct Slexy;

impl Uploader for Slexy {
    fn id(&self) -> String {
        "slexy".into()
    }
    fn name(&self) -> String {
        "Slexy (legacy)".into()
    }
    fn kinds(&self) -> Vec<DataKind> {
        vec![DataKind::Text]
    }
    fn category(&self) -> Category {
        Category::Paste
    }
    fn fields(&self) -> Vec<SettingField> {
        vec![
            SettingField::new("author", "Author", Text),
            SettingField::new("language", "Language", Text).default("text"),
            SettingField::new("expire", "Expire (seconds, 0 = never)", Number).default("0"),
            SettingField::new("private", "Private", Bool).default("false"),
        ]
    }
    fn upload(&self, ctx: &UploadContext, data: &UploadData) -> Result<UploadResult> {
        let text = text_of(data)?;
        let resp = ctx.send(Request::post(format!("{}/index.php/submit", ctx.api("https://slexy.org"))).form(&[
            ("raw_paste", text.as_str()),
            ("author", &ctx.opt("author")),
            ("comment", ""),
            ("desc", ""),
            ("expire", &ctx.opt_or("expire", "0")),
            ("language", &ctx.opt_or("language", "text")),
            ("linenumbers", "1"),
            ("permissions", if ctx.opt_bool("private", false) { "1" } else { "0" }),
            ("submit", "Submit Paste"),
            ("tabbing", "true"),
            ("tabtype", "real"),
        ]))?;
        if !resp.is_success() || !resp.url.contains("/view/") {
            bail!("Slexy did not create a paste (HTTP {}) - the service may be discontinued", resp.status);
        }
        Ok(UploadResult::with_url("Slexy", resp.url.clone(), ""))
    }
}

// ------------------------------------------------------------------------------ Paste.ee

pub struct PasteEe;

impl Uploader for PasteEe {
    fn id(&self) -> String {
        "paste_ee".into()
    }
    fn name(&self) -> String {
        "Paste.ee".into()
    }
    fn kinds(&self) -> Vec<DataKind> {
        vec![DataKind::Text]
    }
    fn category(&self) -> Category {
        Category::Paste
    }
    fn help_url(&self) -> Option<&'static str> {
        Some("https://paste.ee/account/api")
    }
    fn fields(&self) -> Vec<SettingField> {
        vec![
            SettingField::new("api_key", "Application / User Key", Secret).help("From https://paste.ee/account/api"),
            SettingField::new("syntax", "Syntax", Text).default("autodetect"),
            SettingField::new("encrypted", "Encrypted (paste.ee client-side flag)", Bool).default("false"),
        ]
    }
    fn is_configured(&self, o: &toml::Table, s: &Secrets) -> bool {
        has_fields("paste_ee", o, s, &["api_key"], &[])
    }
    fn upload(&self, ctx: &UploadContext, data: &UploadData) -> Result<UploadResult> {
        let key = need(ctx.secret("paste_ee", "api_key"), "Paste.ee key")?;
        let body = serde_json::json!({
            "description": data.name(),
            "encrypted": ctx.opt_bool("encrypted", false),
            "sections": [{"name": data.name(), "syntax": ctx.opt_or("syntax", "autodetect"), "contents": text_of(data)?}],
        });
        let r = ctx.send(Request::post(format!("{}/v1/pastes", ctx.api("https://api.paste.ee"))).header("X-Auth-Token", key).json(&body))?;
        let v = r.json()?;
        let link = json_str(&v, &["link"]).ok_or_else(|| anyhow!("Paste.ee: {}", v.pointer("/errors/0/message").and_then(|m| m.as_str()).map(str::to_string).unwrap_or_else(|| snippet(&r.body))))?;
        let mut res = UploadResult::with_url("Paste.ee", link, &r.body);
        res.handle = handle([("id", json_str(&v, &["id"]).map(str::to_string))]);
        Ok(res)
    }
    fn remote_actions(&self, r: &Remote) -> Vec<RemoteAction> {
        if r.get("id").is_some() { vec![RemoteAction::Delete] } else { vec![] }
    }
    fn remote_action(&self, ctx: &UploadContext, r: &Remote, _: RemoteAction) -> Result<Done> {
        let key = need(ctx.secret("paste_ee", "api_key"), "Paste.ee key")?;
        let url = format!("{}/v1/pastes/{}", ctx.api("https://api.paste.ee"), crate::http::pct(r.need("id")?));
        ok_or_gone("Paste.ee", &ctx.send(Request::delete(url).header("X-Auth-Token", key))?, true)?;
        Ok(Done::Done)
    }
}

// ------------------------------------------------------------------------------ Upaste

pub struct Upaste;

impl Uploader for Upaste {
    fn id(&self) -> String {
        "upaste".into()
    }
    fn name(&self) -> String {
        "uPaste".into()
    }
    fn kinds(&self) -> Vec<DataKind> {
        vec![DataKind::Text]
    }
    fn category(&self) -> Category {
        Category::Paste
    }
    fn fields(&self) -> Vec<SettingField> {
        vec![SettingField::new("user_key", "User Key (optional)", Secret), SettingField::new("public", "Public", Bool).default("false")]
    }
    fn upload(&self, ctx: &UploadContext, data: &UploadData) -> Result<UploadResult> {
        let text = text_of(data)?;
        let mut req = Request::post(format!("{}/api/v2/paste", ctx.api("https://upaste.me")))
            .multipart(crate::multipart::Multipart::new().text("paste", &text).text("privacy", if ctx.opt_bool("public", false) { "0" } else { "1" }).text("expire", "0"));
        if let Some(k) = ctx.secret("upaste", "user_key") {
            req = req.header("Authorization", format!("Bearer {k}"));
        }
        let r = ctx.send(req)?;
        let v = r.json()?;
        let link = json_str(&v, &["paste", "link"]).or(json_str(&v, &["link"])).ok_or_else(|| anyhow!("uPaste: {}", snippet(&r.body)))?;
        Ok(UploadResult::with_url("uPaste", link, &r.body))
    }
}

// ------------------------------------------------------------------------------ OneTimeSecret

pub struct OneTimeSecret;

impl Uploader for OneTimeSecret {
    fn id(&self) -> String {
        "onetimesecret".into()
    }
    fn name(&self) -> String {
        "OneTimeSecret".into()
    }
    fn kinds(&self) -> Vec<DataKind> {
        vec![DataKind::Text]
    }
    fn category(&self) -> Category {
        Category::Paste
    }
    fn fields(&self) -> Vec<SettingField> {
        vec![
            SettingField::new("username", "Account Email (optional)", Text),
            SettingField::new("api_key", "API Key (optional)", Secret),
            crate::anonymous_field("Secrets leave the account out. They can't be destroyed from History then."),
            SettingField::new("ttl", "Lifetime (seconds)", Number).default("604800"),
            SettingField::new("passphrase", "Passphrase (optional)", Secret),
        ]
    }
    fn upload(&self, ctx: &UploadContext, data: &UploadData) -> Result<UploadResult> {
        let text = text_of(data)?;
        let ttl = ctx.opt_or("ttl", "604800");
        let mut form: Vec<(&str, &str)> = vec![("secret", &text), ("ttl", &ttl)];
        let pass = ctx.secret("onetimesecret", "passphrase").map(str::to_string);
        if let Some(p) = pass.as_deref() {
            form.push(("passphrase", p));
        }
        let api = ctx.api("https://onetimesecret.com");
        let mut req = Request::post(format!("{api}/api/v1/share")).form(&form);
        let auth = ots_auth(ctx).filter(|_| !ctx.anonymous());
        if let Some(a) = &auth {
            req = req.header("Authorization", a.clone());
        }
        let r = ctx.send(req)?;
        let v = r.json()?;
        let key = json_str(&v, &["secret_key"]).ok_or_else(|| anyhow!("OneTimeSecret: {}", json_str(&v, &["message"]).map(str::to_string).unwrap_or_else(|| snippet(&r.body))))?;
        let mut res = UploadResult::with_url("OneTimeSecret", format!("{api}/secret/{}", crate::http::pct(key)), "");
        // Only an account can burn its secrets before they are read.
        if auth.is_some() {
            res.handle = handle([("metadata_key", json_str(&v, &["metadata_key"]).map(str::to_string)), ("account", Some("1".into()))]);
            captare_core::logs::hide_values(json_str(&v, &["metadata_key"]));
        }
        Ok(res)
    }
    fn remote_actions(&self, r: &Remote) -> Vec<RemoteAction> {
        if r.get("account").is_some() && r.get("metadata_key").is_some() { vec![RemoteAction::Delete] } else { vec![] }
    }
    fn remote_action(&self, ctx: &UploadContext, r: &Remote, _: RemoteAction) -> Result<Done> {
        let auth = ots_auth(ctx).ok_or_else(|| anyhow!("OneTimeSecret: the account (username and API key) is not set"))?;
        let api = ctx.api("https://onetimesecret.com");
        let resp = ctx.send(Request::post(format!("{api}/api/v1/private/{}/burn", crate::http::pct(r.need("metadata_key")?))).header("Authorization", auth))?;
        ok_or_gone("OneTimeSecret", &resp, true)?;
        Ok(Done::Done)
    }
}

/// The Basic authorization of the OneTimeSecret account, when one is set.
fn ots_auth(ctx: &UploadContext) -> Option<String> {
    use base64::Engine;
    let user = ctx.opt("username");
    let k = ctx.secret("onetimesecret", "api_key")?;
    (!user.trim().is_empty()).then(|| format!("Basic {}", base64::engine::general_purpose::STANDARD.encode(format!("{user}:{k}"))))
}

// ------------------------------------------------------------------------------ PrivateBin

pub struct PrivateBin;

/// PrivateBin v2 paste: AES-256-GCM, key = PBKDF2-SHA256(random 32 bytes ‖ password,
/// 8-byte salt, 100 000 iterations), raw-deflate compressed `{"paste":…}`, `adata` as
/// associated data. The random key goes into the URL fragment (base58) and never
/// reaches the server.
pub(crate) struct PrivateBinPaste {
    pub payload: serde_json::Value,
    pub key: [u8; 32],
}

pub(crate) fn privatebin_encrypt(text: &str, password: &str, expire: &str, format: &str, burn: bool, discussion: bool) -> Result<PrivateBinPaste> {
    use aes_gcm::aead::{Aead, KeyInit, Payload};
    use base64::Engine;
    use rand::Rng;
    use std::io::Write;
    let mut rng = rand::rng();
    let mut key = [0u8; 32];
    rng.fill(&mut key);
    let mut iv = [0u8; 16];
    rng.fill(&mut iv);
    let mut salt = [0u8; 8];
    rng.fill(&mut salt);
    let b64 = base64::engine::general_purpose::STANDARD;
    let adata = serde_json::json!([
        [b64.encode(iv), b64.encode(salt), 100000, 256, 128, "aes", "gcm", "zlib"],
        format,
        if discussion { 1 } else { 0 },
        if burn { 1 } else { 0 }
    ]);
    let mut pass_bytes = key.to_vec();
    pass_bytes.extend_from_slice(password.as_bytes());
    let mut derived = [0u8; 32];
    pbkdf2::pbkdf2_hmac::<sha2::Sha256>(&pass_bytes, &salt, 100_000, &mut derived);
    let plain = serde_json::json!({"paste": text}).to_string();
    let mut enc = flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::default());
    enc.write_all(plain.as_bytes())?;
    let compressed = enc.finish()?;
    type Gcm16 = aes_gcm::AesGcm<aes_gcm::aes::Aes256, aes_gcm::aead::consts::U16>;
    let cipher = Gcm16::new_from_slice(&derived).map_err(|_| anyhow!("bad key"))?;
    let aad = adata.to_string();
    let ct = cipher
        .encrypt(aes_gcm::Nonce::<aes_gcm::aead::consts::U16>::from_slice(&iv), Payload { msg: &compressed, aad: aad.as_bytes() })
        .map_err(|_| anyhow!("encryption failed"))?;
    Ok(PrivateBinPaste { payload: serde_json::json!({"v": 2, "adata": adata, "ct": b64.encode(ct), "meta": {"expire": expire}}), key })
}

impl Uploader for PrivateBin {
    fn id(&self) -> String {
        "privatebin".into()
    }
    fn name(&self) -> String {
        "PrivateBin".into()
    }
    fn kinds(&self) -> Vec<DataKind> {
        vec![DataKind::Text]
    }
    fn category(&self) -> Category {
        Category::Paste
    }
    fn fields(&self) -> Vec<SettingField> {
        vec![
            SettingField::new("url", "Instance URL", Text).default("https://privatebin.net/"),
            SettingField::new("expire", "Expiration", Choice(["5min", "10min", "1hour", "1day", "1week", "1month", "1year", "never"].map(String::from).to_vec())).default("1week"),
            SettingField::new("format", "Format", Choice(vec!["plaintext".into(), "syntaxhighlighting".into(), "markdown".into()])).default("plaintext"),
            SettingField::new("burn", "Burn After Reading", Bool).default("false"),
            SettingField::new("discussion", "Open Discussion", Bool).default("false"),
            SettingField::new("paste_password", "Paste Password (optional)", Secret),
            SettingField::new("username", "HTTP Auth User (optional)", Text),
            SettingField::new("password", "HTTP Auth Password", Secret),
        ]
    }
    fn upload(&self, ctx: &UploadContext, data: &UploadData) -> Result<UploadResult> {
        use base64::Engine;
        let server = format!("{}/", base(&ctx.opt_or("url", "https://privatebin.net/")));
        let p = privatebin_encrypt(
            &text_of(data)?,
            ctx.secret("privatebin", "paste_password").unwrap_or(""),
            &ctx.opt_or("expire", "1week"),
            &ctx.opt_or("format", "plaintext"),
            ctx.opt_bool("burn", false),
            ctx.opt_bool("discussion", false),
        )?;
        let mut req = Request::post(server.clone()).header("X-Requested-With", "JSONHttpRequest").json(&p.payload);
        let user = ctx.opt("username");
        if let (false, Some(pw)) = (user.trim().is_empty(), ctx.secret("privatebin", "password")) {
            req = req.header("Authorization", format!("Basic {}", base64::engine::general_purpose::STANDARD.encode(format!("{user}:{pw}"))));
        }
        let r = ctx.send(req)?;
        if r.status == 401 {
            bail!("PrivateBin server requires authorization");
        }
        let v = r.json()?;
        if v.get("status").and_then(|s| s.as_i64()) != Some(0) {
            bail!("PrivateBin: {}", json_str(&v, &["message"]).unwrap_or("upload failed"));
        }
        let id = json_str(&v, &["id"]).ok_or_else(|| anyhow!("PrivateBin returned no id"))?;
        let frag = bs58::encode(p.key).into_string();
        let mut res = UploadResult::with_url("PrivateBin", format!("{server}?{}#{frag}", crate::http::pct(id)), "");
        if let Some(t) = json_str(&v, &["deletetoken"]) {
            res.deletion_url = Some(format!("{server}?pasteid={}&deletetoken={}", crate::http::pct(id), crate::http::pct(t)));
            res.handle = handle([("pasteid", Some(id.to_string())), ("deletetoken", Some(t.to_string()))]);
        }
        Ok(res)
    }
    fn remote_actions(&self, r: &Remote) -> Vec<RemoteAction> {
        if privatebin_delete(r).is_some() { vec![RemoteAction::Delete] } else { vec![] }
    }
    fn remote_action(&self, ctx: &UploadContext, r: &Remote, _: RemoteAction) -> Result<Done> {
        use base64::Engine;
        // To the paste's own server, with its own delete token (the JSON API of 1.3 and later).
        let (server, id, token) = privatebin_delete(r).ok_or_else(|| anyhow!("no PrivateBin delete token"))?;
        let mut req = Request::post(server.clone()).header("X-Requested-With", "JSONHttpRequest").json(&serde_json::json!({"pasteid": id, "deletetoken": token}));
        // The account's password only goes to the server it is set for.
        let configured = format!("{}/", base(&ctx.opt_or("url", "https://privatebin.net/")));
        let user = ctx.opt("username");
        if let (true, false, Some(pw)) = (configured == server, user.trim().is_empty(), ctx.secret("privatebin", "password")) {
            req = req.header("Authorization", format!("Basic {}", base64::engine::general_purpose::STANDARD.encode(format!("{user}:{pw}"))));
        }
        let resp = ctx.send(req)?;
        let v = resp.json().unwrap_or_default();
        if v.get("status").and_then(|s| s.as_i64()) != Some(0) {
            bail!("PrivateBin: {}", json_str(&v, &["message"]).map(str::to_string).unwrap_or_else(|| snippet(&resp.body)));
        }
        Ok(Done::Done)
    }
}

/// A PrivateBin paste's server, id and delete token: kept in the handle, or (older
/// entries) in its deletion link `<server>?pasteid=<id>&deletetoken=<token>`.
fn privatebin_delete(r: &Remote) -> Option<(String, String, String)> {
    let link = url::Url::parse(r.deletion_url.as_deref().or(r.url.as_deref())?).ok()?;
    let mut server = link.clone();
    server.set_query(None);
    server.set_fragment(None);
    let q = |k: &str| link.query_pairs().find(|(a, _)| a == k).map(|(_, v)| v.into_owned()).filter(|v| !v.is_empty());
    let id = r.get("pasteid").map(str::to_string).or_else(|| q("pasteid"))?;
    let token = r.get("deletetoken").map(str::to_string).or_else(|| q("deletetoken"))?;
    Some((server.to_string(), id, token))
}

#[cfg(test)]
mod privatebin_tests {
    use super::*;
    use aes_gcm::aead::{Aead, KeyInit, Payload};
    use base64::Engine;

    #[test]
    fn privatebin_round_trip() {
        let p = privatebin_encrypt("hello wörld", "pw", "1day", "plaintext", true, false).unwrap();
        let b64 = base64::engine::general_purpose::STANDARD;
        let adata = &p.payload["adata"];
        assert_eq!(adata[0][6], "gcm");
        assert_eq!(adata[3], 1);
        let iv = b64.decode(adata[0][0].as_str().unwrap()).unwrap();
        let salt = b64.decode(adata[0][1].as_str().unwrap()).unwrap();
        let mut pass = p.key.to_vec();
        pass.extend_from_slice(b"pw");
        let mut k = [0u8; 32];
        pbkdf2::pbkdf2_hmac::<sha2::Sha256>(&pass, &salt, 100_000, &mut k);
        type Gcm16 = aes_gcm::AesGcm<aes_gcm::aes::Aes256, aes_gcm::aead::consts::U16>;
        let c = Gcm16::new_from_slice(&k).unwrap();
        let ct = b64.decode(p.payload["ct"].as_str().unwrap()).unwrap();
        let aad = adata.to_string();
        let plain = c.decrypt(aes_gcm::Nonce::<aes_gcm::aead::consts::U16>::from_slice(&iv), Payload { msg: &ct, aad: aad.as_bytes() }).unwrap();
        let mut out = String::new();
        std::io::Read::read_to_string(&mut flate2::read::DeflateDecoder::new(&plain[..]), &mut out).unwrap();
        assert_eq!(serde_json::from_str::<serde_json::Value>(&out).unwrap()["paste"], "hello wörld");
        // Wrong password fails authentication.
        let mut bad = p.key.to_vec();
        bad.extend_from_slice(b"nope");
        let mut k2 = [0u8; 32];
        pbkdf2::pbkdf2_hmac::<sha2::Sha256>(&bad, &salt, 100_000, &mut k2);
        assert!(Gcm16::new_from_slice(&k2).unwrap().decrypt(aes_gcm::Nonce::<aes_gcm::aead::consts::U16>::from_slice(&iv), Payload { msg: &ct, aad: aad.as_bytes() }).is_err());
    }

    #[test]
    fn privatebin_upload_against_mock() {
        let (base, rx) = crate::mock::serve(1, |_| crate::mock::Reply::ok(r#"{"status":0,"id":"abc123","url":"/?abc123","deletetoken":"DT"}"#));
        let mut env = crate::mock::Env::new();
        env.options.insert("url".into(), base.clone().into());
        let d = UploadData::Text { text: "secret".into(), name: "t.txt".into() };
        let r = PrivateBin.upload(&env.ctx(), &d).unwrap();
        let url = r.url.unwrap();
        assert!(url.starts_with(&format!("{base}/?abc123#")), "{url}");
        assert_eq!(r.deletion_url, Some(format!("{base}/?pasteid=abc123&deletetoken=DT")));
        let req = rx.recv().unwrap();
        let body = String::from_utf8(req.body.clone()).unwrap();
        assert!(!body.contains("secret") && body.contains("\"v\":2"));
        assert_eq!(req.header("x-requested-with"), Some("JSONHttpRequest"));
    }
}
