//! URL shorteners.

use anyhow::{anyhow, bail, Result};
use captare_core::config::Secrets;

use super::{base, json_str, need};
use crate::http::{snippet, Request};
use crate::FieldKind::*;
use crate::remote::{clicks, handle, ok_or_gone, Done, Remote, RemoteAction};
use crate::{has_fields, DataKind, SettingField, UploadContext, UploadData, UploadResult, Uploader};

fn long_url(data: &UploadData) -> Result<&str> {
    match data {
        UploadData::Url(u) => Ok(u),
        _ => bail!("URL shorteners only accept URLs"),
    }
}

fn result(host: &str, short: &str, body: &str) -> Result<UploadResult> {
    let s = short.trim();
    if !(s.starts_with("https://") || s.starts_with("http://")) {
        bail!("{host}: {}", snippet(body));
    }
    let mut r = UploadResult::with_url(host, s, body);
    r.short_url = Some(s.to_string());
    Ok(r)
}

/// A click count from a JSON answer: the first of `paths` that holds a number (or a
/// number as text).
fn count_at(v: &serde_json::Value, paths: &[&str]) -> Option<u64> {
    paths.iter().find_map(|p| {
        let x = v.pointer(p)?;
        x.as_u64().or_else(|| x.as_str().and_then(|s| s.trim().parse().ok()))
    })
}

/// The last part of a short link (`https://sho.rt/abc` → `abc`).
fn short_code(r: &Remote) -> Option<String> {
    let u = url::Url::parse(r.short_url.as_deref().or(r.url.as_deref())?).ok()?;
    u.path().trim_matches('/').rsplit('/').next().filter(|c| !c.is_empty()).map(str::to_string)
}

fn get_with(url: &str, pairs: &[(&str, &str)]) -> Result<String> {
    let mut u = url::Url::parse(url)?;
    u.query_pairs_mut().extend_pairs(pairs);
    Ok(u.to_string())
}

// is.gd / v.gd share an API.
pub struct IsGd {
    pub id: &'static str,
    pub host: &'static str,
    pub name: &'static str,
}

impl Uploader for IsGd {
    fn category(&self) -> crate::Category {
        crate::Category::Shortener
    }
    fn id(&self) -> String {
        self.id.into()
    }
    fn name(&self) -> String {
        self.name.into()
    }
    fn kinds(&self) -> Vec<DataKind> {
        vec![DataKind::Url]
    }
    fn upload(&self, ctx: &UploadContext, data: &UploadData) -> Result<UploadResult> {
        let u = get_with(&format!("{}/create.php", ctx.api(&format!("https://{}", self.host))), &[("format", "simple"), ("url", long_url(data)?)])?;
        let resp = ctx.send(Request::get(u))?;
        if resp.body.starts_with("Error") || !resp.is_success() {
            bail!("{}: {}", self.name, snippet(&resp.body));
        }
        result(self.name, &resp.body, &resp.body)
    }
}

pub struct TinyUrl;

impl Uploader for TinyUrl {
    fn category(&self) -> crate::Category {
        crate::Category::Shortener
    }
    fn id(&self) -> String {
        "tinyurl".into()
    }
    fn name(&self) -> String {
        "TinyURL".into()
    }
    fn kinds(&self) -> Vec<DataKind> {
        vec![DataKind::Url]
    }
    fn upload(&self, ctx: &UploadContext, data: &UploadData) -> Result<UploadResult> {
        let u = get_with(&format!("{}/api-create.php", ctx.api("https://tinyurl.com")), &[("url", long_url(data)?)])?;
        let resp = ctx.send(Request::get(u))?.error_for_status()?;
        result("TinyURL", &resp.body, &resp.body)
    }
}

pub struct Dagd;

impl Uploader for Dagd {
    fn category(&self) -> crate::Category {
        crate::Category::Shortener
    }
    fn id(&self) -> String {
        "dagd".into()
    }
    fn name(&self) -> String {
        "da.gd".into()
    }
    fn kinds(&self) -> Vec<DataKind> {
        vec![DataKind::Url]
    }
    fn upload(&self, ctx: &UploadContext, data: &UploadData) -> Result<UploadResult> {
        let u = get_with(&format!("{}/s", ctx.api("https://da.gd")), &[("url", long_url(data)?)])?;
        let resp = ctx.send(Request::get(u))?.error_for_status()?;
        result("da.gd", &resp.body, &resp.body)
    }
}

pub struct Kutt;

impl Uploader for Kutt {
    fn category(&self) -> crate::Category {
        crate::Category::Shortener
    }
    fn id(&self) -> String {
        "kutt".into()
    }
    fn name(&self) -> String {
        "Kutt".into()
    }
    fn kinds(&self) -> Vec<DataKind> {
        vec![DataKind::Url]
    }
    fn fields(&self) -> Vec<SettingField> {
        vec![
            SettingField::new("instance", "Instance URL", Text).default("https://kutt.it"),
            SettingField::new("api_key", "API Key", Secret),
            SettingField::new("domain", "Custom Domain (optional)", Text),
        ]
    }
    fn is_configured(&self, o: &toml::Table, s: &Secrets) -> bool {
        has_fields("kutt", o, s, &["api_key"], &[])
    }
    fn upload(&self, ctx: &UploadContext, data: &UploadData) -> Result<UploadResult> {
        let key = need(ctx.secret("kutt", "api_key"), "Kutt API key")?;
        let mut body = serde_json::json!({ "target": long_url(data)? });
        let domain = ctx.opt("domain");
        if !domain.trim().is_empty() {
            body["domain"] = domain.trim().into();
        }
        let api = format!("{}/api/v2/links", base(&ctx.opt_or("instance", "https://kutt.it")));
        let resp = ctx.send(Request::post(api).header("X-API-KEY", key).json(&body))?;
        let v = resp.json()?;
        if !resp.is_success() {
            bail!("Kutt: {}", json_str(&v, &["error"]).map(str::to_string).unwrap_or_else(|| snippet(&resp.body)));
        }
        let mut r = result("Kutt", json_str(&v, &["link"]).ok_or_else(|| anyhow!("Kutt response has no link"))?, &resp.body)?;
        r.handle = handle([("id", json_str(&v, &["id"]).map(str::to_string))]);
        Ok(r)
    }
    fn remote_actions(&self, r: &Remote) -> Vec<RemoteAction> {
        if r.get("id").is_some() { vec![RemoteAction::Delete, RemoteAction::Clicks] } else { vec![] }
    }
    fn remote_action(&self, ctx: &UploadContext, r: &Remote, a: RemoteAction) -> Result<Done> {
        let key = need(ctx.secret("kutt", "api_key"), "Kutt API key")?;
        let link = format!("{}/api/v2/links/{}", base(&ctx.opt_or("instance", "https://kutt.it")), crate::http::pct(r.need("id")?));
        if a == RemoteAction::Delete {
            ok_or_gone("Kutt", &ctx.send(Request::delete(link).header("X-API-KEY", key))?, true)?;
            return Ok(Done::Done);
        }
        let resp = ctx.send(Request::get(format!("{link}/stats")).header("X-API-KEY", key))?.error_for_status()?;
        let v = resp.json()?;
        Ok(clicks(count_at(&v, &["/visit_count", "/total"]).ok_or_else(|| anyhow!("Kutt: no click count in {}", snippet(&resp.body)))?))
    }
}

pub struct Yourls;

impl Uploader for Yourls {
    fn category(&self) -> crate::Category {
        crate::Category::Shortener
    }
    fn id(&self) -> String {
        "yourls".into()
    }
    fn name(&self) -> String {
        "YOURLS".into()
    }
    fn kinds(&self) -> Vec<DataKind> {
        vec![DataKind::Url]
    }
    fn fields(&self) -> Vec<SettingField> {
        vec![
            SettingField::new("instance", "YOURLS URL", Text).help("e.g. https://sho.rt - the API is /yourls-api.php"),
            SettingField::new("signature", "Signature Token", Secret),
        ]
    }
    fn is_configured(&self, o: &toml::Table, s: &Secrets) -> bool {
        has_fields("yourls", o, s, &["signature"], &["instance"])
    }
    fn upload(&self, ctx: &UploadContext, data: &UploadData) -> Result<UploadResult> {
        let sig = need(ctx.secret("yourls", "signature"), "YOURLS signature")?;
        let api = format!("{}/yourls-api.php", base(&ctx.opt("instance")));
        // POST so the signature never appears in server access logs as a query string.
        let resp = ctx.send(Request::post(api).form(&[
            ("signature", sig),
            ("action", "shorturl"),
            ("format", "json"),
            ("url", long_url(data)?),
        ]))?;
        let v = resp.json()?;
        match json_str(&v, &["shorturl"]) {
            Some(s) => {
                let mut r = result("YOURLS", s, &resp.body)?;
                r.handle = handle([("keyword", json_str(&v, &["url", "keyword"]).map(str::to_string))]);
                Ok(r)
            }
            None => bail!("YOURLS: {}", json_str(&v, &["message"]).map(str::to_string).unwrap_or_else(|| snippet(&resp.body))),
        }
    }
    fn remote_actions(&self, r: &Remote) -> Vec<RemoteAction> {
        // YOURLS itself cannot delete links through its API.
        if r.get("keyword").is_some() || short_code(r).is_some() { vec![RemoteAction::Clicks] } else { vec![] }
    }
    fn remote_action(&self, ctx: &UploadContext, r: &Remote, _: RemoteAction) -> Result<Done> {
        let sig = need(ctx.secret("yourls", "signature"), "YOURLS signature")?;
        let keyword = r.get("keyword").map(str::to_string).or_else(|| short_code(r)).ok_or_else(|| anyhow!("no YOURLS keyword"))?;
        let api = format!("{}/yourls-api.php", base(&ctx.opt("instance")));
        let resp = ctx.send(Request::post(api).form(&[("signature", sig), ("action", "url-stats"), ("format", "json"), ("shorturl", &keyword)]))?.error_for_status()?;
        let v = resp.json()?;
        Ok(clicks(count_at(&v, &["/link/clicks"]).ok_or_else(|| anyhow!("YOURLS: {}", json_str(&v, &["message"]).map(str::to_string).unwrap_or_else(|| snippet(&resp.body))))?))
    }
}

pub struct Shlink;

impl Uploader for Shlink {
    fn category(&self) -> crate::Category {
        crate::Category::Shortener
    }
    fn id(&self) -> String {
        "shlink".into()
    }
    fn name(&self) -> String {
        "Shlink".into()
    }
    fn kinds(&self) -> Vec<DataKind> {
        vec![DataKind::Url]
    }
    fn fields(&self) -> Vec<SettingField> {
        vec![
            SettingField::new("instance", "Shlink URL", Text),
            SettingField::new("api_key", "API Key", Secret),
        ]
    }
    fn is_configured(&self, o: &toml::Table, s: &Secrets) -> bool {
        has_fields("shlink", o, s, &["api_key"], &["instance"])
    }
    fn upload(&self, ctx: &UploadContext, data: &UploadData) -> Result<UploadResult> {
        let key = need(ctx.secret("shlink", "api_key"), "Shlink API key")?;
        let api = format!("{}/rest/v3/short-urls", base(&ctx.opt("instance")));
        let resp = ctx.send(Request::post(api).header("X-Api-Key", key).json(&serde_json::json!({ "longUrl": long_url(data)? })))?;
        let v = resp.json()?;
        if !resp.is_success() {
            bail!("Shlink: {}", json_str(&v, &["detail"]).map(str::to_string).unwrap_or_else(|| snippet(&resp.body)));
        }
        let mut r = result("Shlink", json_str(&v, &["shortUrl"]).ok_or_else(|| anyhow!("Shlink response has no shortUrl"))?, &resp.body)?;
        r.handle = handle([("code", json_str(&v, &["shortCode"]).map(str::to_string)), ("domain", json_str(&v, &["domain"]).map(str::to_string))]);
        Ok(r)
    }
    fn remote_actions(&self, r: &Remote) -> Vec<RemoteAction> {
        if r.get("code").is_some() { vec![RemoteAction::Delete, RemoteAction::Clicks] } else { vec![] }
    }
    fn remote_action(&self, ctx: &UploadContext, r: &Remote, a: RemoteAction) -> Result<Done> {
        let key = need(ctx.secret("shlink", "api_key"), "Shlink API key")?;
        let mut link = format!("{}/rest/v3/short-urls/{}", base(&ctx.opt("instance")), crate::http::pct(r.need("code")?));
        if let Some(d) = r.get("domain") {
            link = get_with(&link, &[("domain", d)])?;
        }
        if a == RemoteAction::Delete {
            let resp = ctx.send(Request::delete(link).header("X-Api-Key", key))?;
            // 422: the server keeps links that were opened more often than it allows deleting.
            if resp.status == 422 {
                bail!("Shlink keeps this link: it was opened more often than the server allows deleting");
            }
            ok_or_gone("Shlink", &resp, true)?;
            return Ok(Done::Done);
        }
        let resp = ctx.send(Request::get(link).header("X-Api-Key", key))?.error_for_status()?;
        let v = resp.json()?;
        Ok(clicks(count_at(&v, &["/visitsSummary/total", "/visitsCount"]).ok_or_else(|| anyhow!("Shlink: no visit count in {}", snippet(&resp.body)))?))
    }
}

// ------------------------------------------------------------------------------ Bitly

pub struct Bitly;

impl Uploader for Bitly {
    fn id(&self) -> String {
        "bitly".into()
    }
    fn name(&self) -> String {
        "Bitly".into()
    }
    fn kinds(&self) -> Vec<DataKind> {
        vec![DataKind::Url]
    }
    fn category(&self) -> crate::Category {
        crate::Category::Shortener
    }
    fn oauth(&self) -> Option<crate::oauth::Flow> {
        Some(crate::oauth::Flow::OAuth2(&crate::oauth::BITLY))
    }
    fn fields(&self) -> Vec<SettingField> {
        let mut f = crate::oauth::client_fields("Register an OAuth app at https://app.bitly.com/settings/api/oauth/ - or skip sign-in and paste a generic access token below.", true);
        f.push(SettingField::new("token", "Generic Access Token (alternative)", Secret).help("https://app.bitly.com/settings/api/"));
        f.push(SettingField::new("domain", "Custom Domain (optional)", Text).default("bit.ly"));
        f
    }
    fn is_configured(&self, o: &toml::Table, s: &Secrets) -> bool {
        has_fields("bitly", o, s, &["token"], &[]) || has_fields("bitly", o, s, &["access_token"], &[])
    }
    fn upload(&self, ctx: &UploadContext, data: &UploadData) -> Result<UploadResult> {
        let token = ctx.secret("bitly", "access_token").or(ctx.secret("bitly", "token")).ok_or_else(|| anyhow!("sign in to Bitly or enter a token"))?;
        log::debug!("bitly: using the {}", if ctx.secret("bitly", "access_token").is_some() { "Bitly sign-in" } else { "token from the settings" });
        let resp = ctx.send(
            Request::post(format!("{}/v4/shorten", ctx.api("https://api-ssl.bitly.com")))
                .header("Authorization", format!("Bearer {token}"))
                .json(&serde_json::json!({"long_url": long_url(data)?, "domain": ctx.opt_or("domain", "bit.ly")})),
        )?;
        let v = resp.json()?;
        let link = json_str(&v, &["link"]).ok_or_else(|| anyhow!("Bitly: {}", json_str(&v, &["description"]).or(json_str(&v, &["message"])).map(str::to_string).unwrap_or_else(|| snippet(&resp.body))))?;
        let mut r = result("Bitly", link, &resp.body)?;
        r.handle = handle([("id", json_str(&v, &["id"]).map(str::to_string))]);
        Ok(r)
    }
    fn remote_actions(&self, r: &Remote) -> Vec<RemoteAction> {
        if r.get("id").is_some() { vec![RemoteAction::Delete, RemoteAction::Clicks] } else { vec![] }
    }
    fn remote_action(&self, ctx: &UploadContext, r: &Remote, a: RemoteAction) -> Result<Done> {
        let token = ctx.secret("bitly", "access_token").or(ctx.secret("bitly", "token")).ok_or_else(|| anyhow!("sign in to Bitly or enter a token"))?;
        let id = r.need("id")?;
        // "bit.ly/abc": the slash is part of the path.
        if !id.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '/' | '-' | '_'))
            || id.split('/').any(|s| s.is_empty() || s == "." || s == "..")
        {
            bail!("invalid Bitlink {id:?}");
        }
        let link = format!("{}/v4/bitlinks/{id}", ctx.api("https://api-ssl.bitly.com"));
        let auth = format!("Bearer {token}");
        if a == RemoteAction::Delete {
            let resp = ctx.send(Request::delete(link).header("Authorization", auth))?;
            // Bitly deletes only links that were never edited.
            if resp.status == 403 || resp.status == 400 {
                bail!("Bitly keeps this link (only links that were never edited can be deleted): {}", snippet(&resp.body));
            }
            ok_or_gone("Bitly", &resp, true)?;
            return Ok(Done::Done);
        }
        let resp = ctx.send(Request::get(format!("{link}/clicks/summary?unit=day&units=-1")).header("Authorization", auth))?.error_for_status()?;
        let v = resp.json()?;
        Ok(clicks(count_at(&v, &["/total_clicks"]).ok_or_else(|| anyhow!("Bitly: no click count in {}", snippet(&resp.body)))?))
    }
}

// ------------------------------------------------------------------------------ Polr

pub struct Polr;

impl Uploader for Polr {
    fn id(&self) -> String {
        "polr".into()
    }
    fn name(&self) -> String {
        "Polr".into()
    }
    fn kinds(&self) -> Vec<DataKind> {
        vec![DataKind::Url]
    }
    fn category(&self) -> crate::Category {
        crate::Category::Shortener
    }
    fn fields(&self) -> Vec<SettingField> {
        vec![
            SettingField::new("url", "Instance URL", Text).help("e.g. https://polr.example.com"),
            SettingField::new("api_key", "API Key", Secret),
            SettingField::new("secret", "Secret Link", Bool).default("false"),
            SettingField::new("polr_v1", "Polr 1.x API", Bool).default("false"),
        ]
    }
    fn is_configured(&self, o: &toml::Table, s: &Secrets) -> bool {
        has_fields("polr", o, s, &["api_key"], &["url"])
    }
    fn upload(&self, ctx: &UploadContext, data: &UploadData) -> Result<UploadResult> {
        let key = need(ctx.secret("polr", "api_key"), "Polr API key")?;
        let host = base(&ctx.opt("url"));
        let u = if ctx.opt_bool("polr_v1", false) {
            get_with(&format!("{host}/api.php"), &[("apikey", key), ("action", "shorten"), ("url", long_url(data)?)])?
        } else {
            let mut pairs = vec![("key", key), ("url", long_url(data)?)];
            if ctx.opt_bool("secret", false) {
                pairs.push(("is_secret", "true"));
            }
            get_with(&format!("{host}/api/v2/action/shorten"), &pairs)?
        };
        let resp = ctx.send(Request::get(u))?;
        if !resp.is_success() {
            bail!("Polr: {}", snippet(&resp.body));
        }
        let mut r = result("Polr", &resp.body, &resp.body)?;
        // The 2.x API can look a link up (with its key when it is secret).
        if !ctx.opt_bool("polr_v1", false) {
            let short = r.short_url.clone().unwrap_or_default();
            let u = url::Url::parse(&short).ok();
            let mut segs = u.as_ref().map(|u| u.path().trim_matches('/').split('/').map(str::to_string).collect::<Vec<_>>()).unwrap_or_default();
            // Secret links are `<ending>/<key>`.
            let key = (segs.len() == 2).then(|| segs.pop()).flatten();
            r.handle = handle([("ending", segs.pop()), ("url_key", key)]);
        }
        Ok(r)
    }
    fn remote_actions(&self, r: &Remote) -> Vec<RemoteAction> {
        if r.get("ending").is_some() { vec![RemoteAction::Clicks] } else { vec![] }
    }
    fn remote_action(&self, ctx: &UploadContext, r: &Remote, _: RemoteAction) -> Result<Done> {
        let key = need(ctx.secret("polr", "api_key"), "Polr API key")?;
        let mut pairs = vec![("key", key), ("url_ending", r.need("ending")?), ("response_type", "json")];
        if let Some(k) = r.get("url_key") {
            pairs.push(("url_key", k));
        }
        let resp = ctx.send(Request::get(get_with(&format!("{}/api/v2/action/lookup", base(&ctx.opt("url"))), &pairs)?))?.error_for_status()?;
        let v = resp.json()?;
        Ok(clicks(count_at(&v, &["/result/clicks"]).ok_or_else(|| anyhow!("Polr: no click count in {}", snippet(&resp.body)))?))
    }
}

// ------------------------------------------------------------------------------ Zero-width shortener

pub struct ZeroWidth;

impl Uploader for ZeroWidth {
    fn id(&self) -> String {
        "zws".into()
    }
    fn name(&self) -> String {
        "Zero Width Shortener".into()
    }
    fn kinds(&self) -> Vec<DataKind> {
        vec![DataKind::Url]
    }
    fn category(&self) -> crate::Category {
        crate::Category::Shortener
    }
    fn fields(&self) -> Vec<SettingField> {
        vec![
            SettingField::new("api_url", "API URL", Text).default("https://api.zws.im"),
            SettingField::new("short_base", "Short Link Base", Text).default("https://zws.im"),
            SettingField::new("token", "Token (self-hosted, optional)", Secret),
        ]
    }
    fn upload(&self, ctx: &UploadContext, data: &UploadData) -> Result<UploadResult> {
        let mut req = Request::post(base(&ctx.opt_or("api_url", "https://api.zws.im"))).json(&serde_json::json!({"url": long_url(data)?}));
        if let Some(t) = ctx.secret("zws", "token") {
            req = req.header("Authorization", format!("Bearer {t}"));
        }
        let resp = ctx.send(req)?;
        let v = resp.json()?;
        if let Some(u) = json_str(&v, &["url"]) {
            return result("Zero Width Shortener", u, &resp.body);
        }
        let short = json_str(&v, &["short"]).ok_or_else(|| anyhow!("zws: {}", snippet(&resp.body)))?;
        result("Zero Width Shortener", &format!("{}/{short}", base(&ctx.opt_or("short_base", "https://zws.im"))), &resp.body)
    }
}

// ------------------------------------------------------------------------------ Legacy http-only shorteners

/// ShareX's old shorteners only ever offered plain-HTTP APIs and are believed defunct.
/// They are kept for completeness but refuse to run unless "Allow Insecure HTTP" is on.
pub struct Legacy {
    pub id: &'static str,
    pub name: &'static str,
    pub endpoint: &'static str,
    pub param: &'static str,
    /// turl.ca answers "SUCCESS:<code>"; the others return the short URL directly or as JSON.
    pub kind: LegacyKind,
}

#[derive(Clone, Copy)]
pub enum LegacyKind {
    Turl,
    QrNetJson,
    Plain,
}

impl Uploader for Legacy {
    fn id(&self) -> String {
        self.id.into()
    }
    fn name(&self) -> String {
        format!("{} (legacy, HTTP only)", self.name)
    }
    fn kinds(&self) -> Vec<DataKind> {
        vec![DataKind::Url]
    }
    fn category(&self) -> crate::Category {
        crate::Category::Shortener
    }
    fn upload(&self, ctx: &UploadContext, data: &UploadData) -> Result<UploadResult> {
        if !ctx.settings.allow_insecure_http {
            bail!("{} only supports unencrypted HTTP; enable \"Allow Insecure HTTP\" in settings to use it", self.name);
        }
        let u = get_with(&ctx.api(self.endpoint), &[(self.param, long_url(data)?)])?;
        let resp = ctx.send(Request::get(u))?;
        let body = resp.body.trim();
        let short = match self.kind {
            LegacyKind::Turl => body.strip_prefix("SUCCESS:").map(|c| format!("http://turl.ca/{c}")),
            LegacyKind::QrNetJson => serde_json::from_str::<serde_json::Value>(body).ok().and_then(|v| json_str(&v, &["url"]).map(str::to_string)),
            LegacyKind::Plain => Some(body.to_string()),
        }
        .ok_or_else(|| anyhow!("{}: {}", self.name, snippet(body)))?;
        result(self.name, &short, body)
    }
}

#[cfg(test)]
mod extra_tests {
    use super::*;
    use crate::mock::{serve, Env, Reply};

    #[test]
    fn bitly_token() {
        let (base, rx) = serve(1, |_| Reply::ok(r#"{"link":"https://bit.ly/3abc"}"#));
        let mut env = Env::new();
        env.options.insert("api_base".into(), base.into());
        env.secrets.set("bitly.token", "TK");
        let r = Bitly.upload(&env.ctx(), &UploadData::Url("https://example.com/x".into())).unwrap();
        assert_eq!(r.short_url.as_deref(), Some("https://bit.ly/3abc"));
        let req = rx.recv().unwrap();
        assert_eq!(req.header("authorization"), Some("Bearer TK"));
        assert!(String::from_utf8_lossy(&req.body).contains("\"long_url\":\"https://example.com/x\""));
    }

    #[test]
    fn legacy_requires_insecure_opt_in() {
        let mut env = Env::new();
        env.settings.allow_insecure_http = false;
        let t = Legacy { id: "turl", name: "turl.ca", endpoint: "http://turl.ca/api.php", param: "url", kind: LegacyKind::Turl };
        assert!(t.upload(&env.ctx(), &UploadData::Url("https://a.b".into())).unwrap_err().to_string().contains("Allow Insecure HTTP"));
        let (base, _rx) = serve(1, |_| Reply::ok("SUCCESS:xyz"));
        env.settings.allow_insecure_http = true;
        env.options.insert("api_base".into(), base.into());
        let r = t.upload(&env.ctx(), &UploadData::Url("https://a.b".into())).unwrap();
        assert_eq!(r.short_url.as_deref(), Some("http://turl.ca/xyz"));
    }
}
