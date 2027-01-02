//! Browser sign-in for uploaders (OAuth 2.0 with PKCE, OAuth 1.0a for Flickr).
//!
//! ShareX's public source ships without API keys (official builds inject private ones),
//! so every OAuth service here uses **your own** client ID/secret, registered in the
//! provider's developer console with the redirect URI [`REDIRECT_URI`].
//!
//! Flow: a loopback listener on `127.0.0.1:41785` receives the redirect, the `state`
//! value is checked (CSRF), the code is exchanged with PKCE (S256) where the provider
//! supports it, and the tokens are returned to the caller to store in `Secrets`.

use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Context, Result};
use base64::Engine;
use captare_core::config::{Secrets, UploadSettings};
use captare_core::logs::hide_values;
use hmac::{Hmac, Mac};
use rand::Rng;
use sha2::{Digest, Sha256};

use crate::http::{pct, snippet, Http, Monitor, Request, Response};
use crate::{FieldKind, Registry, SettingField, UploadContext};

/// Fixed loopback port, so the redirect URI can be registered exactly once.
pub const REDIRECT_PORT: u16 = 41785;
pub const REDIRECT_URI: &str = "http://127.0.0.1:41785/callback";
const TIMEOUT: Duration = Duration::from_secs(300);

/// An OAuth 2.0 provider.
#[derive(Debug)]
pub struct Provider {
    pub name: &'static str,
    pub auth_url: &'static str,
    pub token_url: &'static str,
    /// Space-separated scopes ("" for none).
    pub scopes: &'static str,
    pub pkce: bool,
    /// The provider insists on a client secret for the code exchange.
    pub secret_required: bool,
    /// Extra query parameters for the authorization URL.
    pub extra_auth: &'static [(&'static str, &'static str)],
}

#[derive(Debug, Clone, Copy)]
pub enum Flow {
    OAuth2(&'static Provider),
    /// Flickr OAuth 1.0a (consumer key + secret).
    Flickr,
}

pub const GOOGLE_DRIVE: Provider = Provider {
    name: "Google",
    auth_url: "https://accounts.google.com/o/oauth2/v2/auth",
    token_url: "https://oauth2.googleapis.com/token",
    scopes: "https://www.googleapis.com/auth/drive.file",
    pkce: true,
    secret_required: true,
    extra_auth: &[("access_type", "offline"), ("prompt", "consent")],
};
// "youtube" covers uploading and deleting (from History) the account's videos.
pub const GOOGLE_YOUTUBE: Provider = Provider { scopes: "https://www.googleapis.com/auth/youtube", ..GOOGLE_DRIVE };
pub const GOOGLE_STORAGE: Provider =
    Provider { scopes: "https://www.googleapis.com/auth/devstorage.read_write", ..GOOGLE_DRIVE };
pub const DROPBOX: Provider = Provider {
    name: "Dropbox",
    auth_url: "https://www.dropbox.com/oauth2/authorize",
    token_url: "https://api.dropboxapi.com/oauth2/token",
    scopes: "",
    pkce: true,
    secret_required: false,
    extra_auth: &[("token_access_type", "offline")],
};
pub const MICROSOFT: Provider = Provider {
    name: "Microsoft",
    auth_url: "https://login.microsoftonline.com/common/oauth2/v2.0/authorize",
    token_url: "https://login.microsoftonline.com/common/oauth2/v2.0/token",
    scopes: "offline_access Files.ReadWrite",
    pkce: true,
    secret_required: false,
    extra_auth: &[],
};
pub const BOX: Provider = Provider {
    name: "Box",
    auth_url: "https://account.box.com/api/oauth2/authorize",
    token_url: "https://api.box.com/oauth2/token",
    scopes: "",
    pkce: false,
    secret_required: true,
    extra_auth: &[],
};
pub const IMGUR: Provider = Provider {
    name: "Imgur",
    auth_url: "https://api.imgur.com/oauth2/authorize",
    token_url: "https://api.imgur.com/oauth2/token",
    scopes: "",
    pkce: false,
    secret_required: true,
    extra_auth: &[],
};
pub const GITHUB: Provider = Provider {
    name: "GitHub",
    auth_url: "https://github.com/login/oauth/authorize",
    token_url: "https://github.com/login/oauth/access_token",
    scopes: "gist",
    pkce: true,
    secret_required: true,
    extra_auth: &[],
};
pub const BITLY: Provider = Provider {
    name: "Bitly",
    auth_url: "https://bitly.com/oauth/authorize",
    token_url: "https://api-ssl.bitly.com/oauth/access_token",
    scopes: "",
    pkce: false,
    secret_required: true,
    extra_auth: &[],
};

/// Settings fields every OAuth uploader shows: client credentials + the sign-in button.
pub fn client_fields(console_help: &'static str, secret_required: bool) -> Vec<SettingField> {
    vec![
        SettingField::new("client_id", "Client ID", FieldKind::Secret).help(console_help),
        SettingField::new(
            "client_secret",
            if secret_required { "Client Secret" } else { "Client Secret (optional)" },
            FieldKind::Secret,
        )
        .help("Redirect URI to register: http://127.0.0.1:41785/callback"),
        SettingField::new("sign_in", "Account", FieldKind::OAuthSignIn),
    ]
}

const TOKEN_FIELDS: &[&str] =
    &["access_token", "refresh_token", "expires_at", "oauth_token", "oauth_token_secret", "user_nsid", "username"];

pub fn is_signed_in(id: &str, secrets: &Secrets) -> bool {
    secrets.get(&format!("{id}.access_token")).is_some() || secrets.get(&format!("{id}.oauth_token")).is_some()
}

/// Secret keys to remove when signing out.
pub fn sign_out_keys(id: &str) -> Vec<String> {
    TOKEN_FIELDS.iter().map(|f| format!("{id}.{f}")).collect()
}

/// Run the browser sign-in for uploader `id` and return the secrets to persist.
pub fn authorize(
    registry: &Registry,
    id: &str,
    _options: &toml::Table,
    secrets: &Secrets,
    settings: &UploadSettings,
    open_url: &dyn Fn(&str) -> Result<()>,
    cancel: &AtomicBool,
) -> Result<Vec<(String, String)>> {
    let up = registry.get(id).ok_or_else(|| anyhow!("unknown uploader {id:?}"))?;
    let flow = up.oauth().ok_or_else(|| anyhow!("{} does not use a browser sign-in", up.name()))?;
    let client_id = secrets
        .get(&format!("{id}.client_id"))
        .ok_or_else(|| anyhow!("enter your {} client ID first", up.name()))?
        .to_string();
    let client_secret = secrets.get(&format!("{id}.client_secret")).map(str::to_string);
    // The user's proxy/timeout settings apply to the token exchange too.
    let settings = settings.clone();
    let listener = bind_loopback(REDIRECT_PORT)?;
    let start = Instant::now();
    log::info!("{id}: sign-in started, waiting for the browser on 127.0.0.1:{REDIRECT_PORT}");
    let r = run_flow(flow, id, &client_id, client_secret, listener, &settings, open_url, cancel);
    let ms = start.elapsed().as_millis();
    match &r {
        Ok(_) => log::info!("{id}: signed in after {ms} ms"),
        Err(e) if crate::is_cancelled(e) => log::info!("{id}: sign-in cancelled after {ms} ms"),
        // The caller reports the error itself.
        Err(_) => log::debug!("{id}: sign-in failed after {ms} ms"),
    }
    r
}

#[allow(clippy::too_many_arguments)]
fn run_flow(
    flow: Flow,
    id: &str,
    client_id: &str,
    client_secret: Option<String>,
    listener: TcpListener,
    settings: &UploadSettings,
    open_url: &dyn Fn(&str) -> Result<()>,
    cancel: &AtomicBool,
) -> Result<Vec<(String, String)>> {
    match flow {
        Flow::OAuth2(p) => {
            if p.secret_required && client_secret.is_none() {
                bail!("{} requires a client secret", p.name);
            }
            let tok = authorize_oauth2(p, p.auth_url, p.token_url, client_id, client_secret.as_deref(), listener, REDIRECT_URI, settings, open_url, cancel)?;
            Ok(tok.into_secrets(id))
        }
        Flow::Flickr => {
            let secret = client_secret.ok_or_else(|| anyhow!("Flickr requires the API secret"))?;
            let t = flickr_authorize(FLICKR_OAUTH, client_id, &secret, listener, REDIRECT_URI, settings, open_url, cancel)?;
            Ok(vec![
                (format!("{id}.oauth_token"), t.token),
                (format!("{id}.oauth_token_secret"), t.token_secret),
                (format!("{id}.user_nsid"), t.user_nsid),
            ])
        }
    }
}

/// Waits a little for the port: a sign-in that was just cancelled may still hold it.
fn bind_loopback(port: u16) -> Result<TcpListener> {
    let deadline = Instant::now() + Duration::from_secs(6);
    let mut waiting = false;
    loop {
        match TcpListener::bind(("127.0.0.1", port)) {
            Err(e) if e.kind() == std::io::ErrorKind::AddrInUse && Instant::now() < deadline => {
                if !waiting {
                    log::debug!("port {port} is in use, waiting up to 6 s for it");
                    waiting = true;
                }
                std::thread::sleep(Duration::from_millis(100))
            }
            r => return r.with_context(|| format!("cannot listen on 127.0.0.1:{port} for the sign-in redirect (is another sign-in running?)")),
        }
    }
}

/// Tokens from a successful exchange or refresh.
#[derive(Debug, Clone)]
pub struct Tokens {
    pub access_token: String,
    pub refresh_token: Option<String>,
    /// Unix seconds, 0 when the token does not expire.
    pub expires_at: i64,
}

impl Tokens {
    fn into_secrets(self, id: &str) -> Vec<(String, String)> {
        let mut v = vec![(format!("{id}.access_token"), self.access_token)];
        if let Some(r) = self.refresh_token {
            v.push((format!("{id}.refresh_token"), r));
        }
        v.push((format!("{id}.expires_at"), self.expires_at.to_string()));
        v
    }
}

fn random_token(bytes: usize) -> String {
    let mut b = vec![0u8; bytes];
    rand::rng().fill(&mut b[..]);
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(b)
}

/// PKCE S256 challenge for a verifier.
pub fn pkce_challenge(verifier: &str) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn authorize_oauth2(
    p: &Provider,
    auth_url: &str,
    token_url: &str,
    client_id: &str,
    client_secret: Option<&str>,
    listener: TcpListener,
    redirect_uri: &str,
    settings: &UploadSettings,
    open_url: &dyn Fn(&str) -> Result<()>,
    cancel: &AtomicBool,
) -> Result<Tokens> {
    let state = random_token(24);
    let verifier = random_token(48);
    let mut url = url::Url::parse(auth_url)?;
    {
        let mut q = url.query_pairs_mut();
        q.append_pair("response_type", "code")
            .append_pair("client_id", client_id)
            .append_pair("redirect_uri", redirect_uri)
            .append_pair("state", &state);
        if !p.scopes.is_empty() {
            q.append_pair("scope", p.scopes);
        }
        if p.pkce {
            q.append_pair("code_challenge", &pkce_challenge(&verifier)).append_pair("code_challenge_method", "S256");
        }
        for (k, v) in p.extra_auth {
            q.append_pair(k, v);
        }
    }
    hide_values([state.as_str(), verifier.as_str()]);
    log::debug!(
        "{}: opening {} in the browser (scopes: {}; PKCE: {}; client secret: {})",
        p.name,
        crate::http::redact_url(auth_url),
        if p.scopes.is_empty() { "default" } else { p.scopes },
        p.pkce,
        client_secret.is_some()
    );
    open_url(url.as_str())?;
    // Only a callback carrying our `state` counts; anything else (another web page
    // poking the loopback port) is answered with 400 and ignored.
    let params = wait_for_redirect(&listener, cancel, &|q| param(q, "state") == Some(state.as_str()))?;
    let get = |k: &str| params.iter().find(|(a, _)| a == k).map(|(_, v)| v.clone());
    if get("state").as_deref() != Some(state.as_str()) {
        bail!("sign-in response did not match this request (state mismatch); please try again");
    }
    if let Some(err) = get("error") {
        bail!("{} sign-in was refused: {err} {}", p.name, get("error_description").unwrap_or_default());
    }
    let code = get("code").ok_or_else(|| anyhow!("sign-in returned no authorization code"))?;
    hide_values([code.as_str()]);
    log::debug!("{}: exchanging the code for tokens", p.name);
    let mut form: Vec<(&str, &str)> =
        vec![("grant_type", "authorization_code"), ("code", &code), ("redirect_uri", redirect_uri), ("client_id", client_id)];
    if let Some(s) = client_secret {
        form.push(("client_secret", s));
    }
    if p.pkce {
        form.push(("code_verifier", &verifier));
    }
    token_request(token_url, &form, settings, cancel)
}

/// POST a token request and parse the JSON (or form-encoded, e.g. Bitly) reply.
pub(crate) fn token_request(token_url: &str, form: &[(&str, &str)], settings: &UploadSettings, cancel: &AtomicBool) -> Result<Tokens> {
    let http = Http::new(settings)?;
    static NOOP: fn(u64, u64) = |_, _| {};
    let resp = http.send(Request::post(token_url).header("Accept", "application/json").form(form), &Monitor { progress: &NOOP, cancel })?;
    parse_tokens(&resp)
}

fn parse_tokens(resp: &Response) -> Result<Tokens> {
    let now = chrono::Utc::now().timestamp();
    let (access, refresh, expires_in, error) = if let Ok(v) = serde_json::from_str::<serde_json::Value>(&resp.body) {
        let s = |k: &str| v.get(k).and_then(|x| x.as_str()).map(str::to_string);
        let exp = v.get("expires_in").and_then(|x| x.as_i64().or_else(|| x.as_str().and_then(|s| s.parse().ok())));
        (s("access_token"), s("refresh_token"), exp, s("error_description").or_else(|| s("error")))
    } else {
        let pairs: Vec<(String, String)> = url::form_urlencoded::parse(resp.body.as_bytes()).into_owned().collect();
        let g = |k: &str| pairs.iter().find(|(a, _)| a == k).map(|(_, b)| b.clone());
        (g("access_token"), g("refresh_token"), g("expires_in").and_then(|e| e.parse().ok()), g("error"))
    };
    match access {
        Some(a) if resp.is_success() && !a.is_empty() => {
            hide_values(std::iter::once(a.as_str()).chain(refresh.as_deref()));
            log::debug!(
                "got an access token {}, {} refresh token",
                expires_in.map_or("that does not expire".to_string(), |e| format!("for {e} s")),
                if refresh.is_some() { "with a" } else { "without a" }
            );
            Ok(Tokens { access_token: a, refresh_token: refresh, expires_at: expires_in.map(|e| now.saturating_add(e)).unwrap_or(0) })
        }
        _ => {
            let message = format!("token request failed (HTTP {}): {}", resp.status, error.unwrap_or_else(|| snippet(&resp.body)));
            // A refused request (a spent or revoked refresh token, say) is not tried again.
            if resp.is_success() { bail!(message) } else { Err(crate::HttpStatus { status: resp.status, message }.into()) }
        }
    }
}

fn param<'a>(q: &'a [(String, String)], k: &str) -> Option<&'a str> {
    q.iter().find(|(a, _)| a == k).map(|(_, v)| v.as_str())
}

type Accept<'a> = &'a dyn Fn(&[(String, String)]) -> bool;

/// Wait for the browser to hit the loopback listener with a callback that `accept`s;
/// returns its query parameters. Unrelated or broken connections never abort the flow.
fn wait_for_redirect(listener: &TcpListener, cancel: &AtomicBool, accept: Accept) -> Result<Vec<(String, String)>> {
    listener.set_nonblocking(true)?;
    let deadline = Instant::now() + TIMEOUT;
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err(crate::Cancelled("sign-in cancelled").into());
        }
        if Instant::now() > deadline {
            log::debug!("no answer from the browser in {} s", TIMEOUT.as_secs());
            bail!("sign-in timed out after 5 minutes");
        }
        match listener.accept() {
            Ok((stream, _)) => {
                match handle_redirect(stream, accept) {
                    Ok(Some(params)) => return Ok(params),
                    Ok(None) => {}
                    Err(e) => log::debug!("ignoring loopback connection: {e:#}"),
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => std::thread::sleep(Duration::from_millis(100)),
            Err(e) => return Err(e.into()),
        }
    }
}

/// Serve one request. Returns the query parameters for `/callback`, `None` for other
/// paths (favicon probes etc.).
fn handle_redirect(mut stream: TcpStream, accept: Accept) -> Result<Option<Vec<(String, String)>>> {
    stream.set_nonblocking(false)?;
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    let mut line = String::new();
    BufReader::new(std::io::Read::take(&stream, 8192)).read_line(&mut line)?;
    let target = line.split_whitespace().nth(1).unwrap_or("");
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    if path != "/callback" {
        log::debug!("ignoring a loopback request that is not the callback ({} bytes of path)", path.len());
        let _ = stream.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
        return Ok(None);
    }
    let params: Vec<(String, String)> = url::form_urlencoded::parse(query.as_bytes()).into_owned().collect();
    // Names only: the values are codes and tokens.
    let names = || params.iter().map(|(k, _)| snippet(k)).collect::<Vec<_>>().join(", ");
    if !accept(&params) {
        log::warn!("sign-in callback refused: it does not belong to this sign-in (parameters: {})", names());
        let _ = stream.write_all(b"HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
        return Ok(None);
    }
    log::debug!("sign-in callback received (parameters: {})", names());
    let ok = !params.iter().any(|(k, _)| k == "error" || k == "denied");
    let body = if ok {
        "<!doctype html><meta charset=utf-8><title>Captare</title><body style=\"font-family:sans-serif;text-align:center;padding-top:15vh\"><h2>Signed in to Captare</h2><p>You can close this tab.</p>"
    } else {
        "<!doctype html><meta charset=utf-8><title>Captare</title><body style=\"font-family:sans-serif;text-align:center;padding-top:15vh\"><h2>Sign-in was cancelled</h2><p>You can close this tab.</p>"
    };
    if let Err(e) = write!(
        stream,
        "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n{body}",
        body.len()
    ) {
        log::debug!("cannot show the \"signed in\" page: {e}");
    }
    Ok(Some(params))
}

/// Tokens refreshed since the app started, by (token URL, client ID, the refresh token
/// used). Some services (Box) take a refresh token only once, and an upload may still hold
/// the old one: a retry, a parallel upload or the next file of a batch.
type Refreshed = std::collections::HashMap<(String, String, String), Tokens>;
static REFRESHED: std::sync::LazyLock<std::sync::Mutex<Refreshed>> = std::sync::LazyLock::new(Default::default);

/// Every renewal since the app started, in order: the refresh token used, and the access and
/// refresh tokens it gave. Apart from [`REFRESHED`], which is locked while a server answers.
static RENEWALS: std::sync::Mutex<Vec<(String, String, String)>> = std::sync::Mutex::new(Vec::new());

/// Put the values an upload changed into `secrets`. Tokens an uploader renewed only while the
/// sign-in they come from is still the one stored: the user may have signed out or in to another
/// account during a long upload, or another upload may have renewed the tokens again since
/// (a refresh token such as Box's works once, so the older one would end the sign-in).
/// Returns the keys of the values that were put in.
pub fn store_updated(secrets: &mut Secrets, updated: Vec<(String, String)>) -> Vec<String> {
    let renewals = RENEWALS.lock().unwrap_or_else(|e| e.into_inner());
    // The destinations whose tokens are left out; an access token comes before the others.
    let mut left_out = Vec::new();
    let mut stored = Vec::new();
    for (k, v) in updated {
        if let Some((id, field)) = k.rsplit_once('.') {
            if field == "access_token" {
                left_out.retain(|o| o != id);
                if !is_current(&renewals, secrets, id, &v) {
                    log::info!("{id}: tokens renewed for an earlier sign-in, or renewed again since, are not kept");
                    left_out.push(id.to_string());
                }
            }
            if TOKEN_FIELDS.contains(&field) && left_out.iter().any(|o| o == id) {
                continue;
            }
        }
        stored.push(k.clone());
        secrets.set(k, v);
    }
    stored
}

/// Whether `access` comes from the sign-in of `id` in `secrets`: from its refresh token, or from
/// one that gave. A token that wasn't renewed here is not judged.
fn is_current(renewals: &[(String, String, String)], secrets: &Secrets, id: &str, access: &str) -> bool {
    let stored = secrets.get(&format!("{id}.access_token"));
    if !renewals.iter().any(|(_, a, _)| a == access) || stored == Some(access) {
        return true;
    }
    let Some(mut refresh) = secrets.get(&format!("{id}.refresh_token")) else { return false };
    // Only what came after the stored one: with a refresh token that stays the same, the
    // renewals before it were made with it too.
    let from = renewals.iter().position(|(_, a, _)| Some(a.as_str()) == stored).map_or(0, |i| i + 1);
    for (used, a, next) in &renewals[from..] {
        if used == refresh {
            if a == access {
                return true;
            }
            refresh = next;
        }
    }
    false
}

/// A valid bearer token for `id`, refreshing it when it is about to expire.
/// Returns the token and any secrets that changed (must be persisted by the app).
pub(crate) fn bearer(ctx: &UploadContext, id: &str, p: &Provider) -> Result<(String, Vec<(String, String)>)> {
    let token = ctx.secret(id, "access_token").ok_or_else(|| anyhow!("sign in to {} first (uploader settings → Sign in)", p.name))?;
    let expires_at: i64 = ctx.secret(id, "expires_at").and_then(|v| v.parse().ok()).unwrap_or(0);
    let now = chrono::Utc::now().timestamp();
    if expires_at == 0 || expires_at > now + 60 {
        if expires_at > 0 {
            log::debug!("{id}: the access token is good for {} s", expires_at - now);
        }
        return Ok((token.to_string(), vec![]));
    }
    log::debug!("{id}: the access token {}, renewing it", if expires_at > now { "is about to expire" } else { "has expired" });
    let mut refresh = ctx
        .secret(id, "refresh_token")
        .ok_or_else(|| anyhow!("{} session expired; sign in again", p.name))?
        .to_string();
    let client_id = ctx.secret(id, "client_id").unwrap_or_default().to_string();
    let secret = ctx.secret(id, "client_secret").map(str::to_string);
    // Tests point `api_base` at a mock server that also serves the token endpoint.
    let token_url = if ctx.opt("api_base").trim().is_empty() { p.token_url.to_string() } else { format!("{}/token", ctx.api(p.token_url)) };
    // Held during the request, so parallel uploads don't spend the same refresh token.
    let mut done = REFRESHED.lock().unwrap_or_else(|e| e.into_inner());
    let key = |refresh: &str| (token_url.clone(), client_id.clone(), refresh.to_string());
    for _ in 0..=done.len() {
        let Some(t) = done.get(&key(&refresh)) else { break };
        if t.expires_at == 0 || t.expires_at > now + 60 {
            log::debug!("{id}: using the token another upload already renewed");
            let t = t.clone();
            return Ok((t.access_token.clone(), t.into_secrets(id)));
        }
        match &t.refresh_token {
            Some(next) if *next != refresh => refresh = next.clone(),
            _ => break,
        }
    }
    let mut form: Vec<(&str, &str)> = vec![("grant_type", "refresh_token"), ("refresh_token", &refresh), ("client_id", &client_id)];
    if let Some(s) = secret.as_deref() {
        form.push(("client_secret", s));
    }
    let mut t = token_request(&token_url, &form, ctx.settings, ctx.cancel).map_err(|e| {
        log::debug!("{id}: renewing the {} token failed", p.name);
        // 400 invalid_grant / 401: the sign-in itself is no longer valid.
        match e.downcast_ref::<crate::HttpStatus>().map(|s| s.status) {
            Some(400 | 401) => e.context(format!("{} session expired; sign in again", p.name)),
            _ => e,
        }
    })?;
    log::info!("{id}: {} sign-in renewed", p.name);
    if t.refresh_token.is_none() {
        t.refresh_token = Some(refresh.clone());
    }
    RENEWALS.lock().unwrap_or_else(|e| e.into_inner()).push((refresh.clone(), t.access_token.clone(), t.refresh_token.clone().unwrap_or_default()));
    done.insert(key(&refresh), t.clone());
    let access = t.access_token.clone();
    let changed = t.into_secrets(id);
    // At once, for the app to save: the old tokens may be spent, and the upload can still take
    // long, fail or be cut off.
    crate::browse::queue_updated_secrets(changed.clone());
    Ok((access, changed))
}

// ------------------------------------------------------------------------------ OAuth 1.0a

pub struct OAuth1Urls {
    pub request_token: &'static str,
    pub authorize: &'static str,
    pub access_token: &'static str,
}

pub const FLICKR_OAUTH: OAuth1Urls = OAuth1Urls {
    request_token: "https://www.flickr.com/services/oauth/request_token",
    authorize: "https://www.flickr.com/services/oauth/authorize",
    access_token: "https://www.flickr.com/services/oauth/access_token",
};

pub struct OAuth1Token {
    pub token: String,
    pub token_secret: String,
    pub user_nsid: String,
}

/// OAuth 1.0a HMAC-SHA1 signature over `method`, `url` and all parameters
/// (oauth_* and request parameters, excluding file bodies).
pub fn oauth1_signature(method: &str, url: &str, params: &[(String, String)], consumer_secret: &str, token_secret: &str) -> String {
    let mut enc: Vec<(String, String)> = params.iter().map(|(k, v)| (pct(k), pct(v))).collect();
    enc.sort();
    let param_str = enc.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join("&");
    let base = format!("{}&{}&{}", method.to_ascii_uppercase(), pct(url), pct(&param_str));
    let key = format!("{}&{}", pct(consumer_secret), pct(token_secret));
    let mut mac = Hmac::<sha1::Sha1>::new_from_slice(key.as_bytes()).expect("HMAC key");
    mac.update(base.as_bytes());
    base64::engine::general_purpose::STANDARD.encode(mac.finalize().into_bytes())
}

/// Build the signed oauth_* parameters for a request.
pub fn oauth1_params(
    method: &str,
    url: &str,
    request_params: &[(String, String)],
    consumer_key: &str,
    consumer_secret: &str,
    token: Option<(&str, &str)>,
    extra_oauth: &[(&str, &str)],
) -> Vec<(String, String)> {
    let nonce: String = random_token(16).chars().filter(|c| c.is_ascii_alphanumeric()).collect();
    let mut oauth: Vec<(String, String)> = vec![
        ("oauth_consumer_key".into(), consumer_key.into()),
        ("oauth_nonce".into(), nonce),
        ("oauth_signature_method".into(), "HMAC-SHA1".into()),
        ("oauth_timestamp".into(), chrono::Utc::now().timestamp().to_string()),
        ("oauth_version".into(), "1.0".into()),
    ];
    if let Some((t, _)) = token {
        oauth.push(("oauth_token".into(), t.into()));
    }
    for (k, v) in extra_oauth {
        oauth.push(((*k).into(), (*v).into()));
    }
    let mut all = oauth.clone();
    all.extend(request_params.iter().cloned());
    let sig = oauth1_signature(method, url, &all, consumer_secret, token.map(|t| t.1).unwrap_or(""));
    oauth.push(("oauth_signature".into(), sig));
    oauth
}

pub fn oauth1_header(oauth: &[(String, String)]) -> String {
    format!("OAuth {}", oauth.iter().map(|(k, v)| format!("{}=\"{}\"", pct(k), pct(v))).collect::<Vec<_>>().join(", "))
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn flickr_authorize(
    urls: OAuth1Urls,
    key: &str,
    secret: &str,
    listener: TcpListener,
    redirect_uri: &str,
    settings: &UploadSettings,
    open_url: &dyn Fn(&str) -> Result<()>,
    cancel: &AtomicBool,
) -> Result<OAuth1Token> {
    let http = Http::new(settings)?;
    static NOOP: fn(u64, u64) = |_, _| {};
    let mon = Monitor { progress: &NOOP, cancel };
    let p = oauth1_params("POST", urls.request_token, &[], key, secret, None, &[("oauth_callback", redirect_uri)]);
    let r = http.send(Request::post(urls.request_token).header("Authorization", oauth1_header(&p)), &mon)?.error_for_status()?;
    let form: Vec<(String, String)> = url::form_urlencoded::parse(r.body.as_bytes()).into_owned().collect();
    let g = |f: &[(String, String)], k: &str| f.iter().find(|(a, _)| a == k).map(|(_, b)| b.clone());
    let req_token = g(&form, "oauth_token").ok_or_else(|| anyhow!("Flickr: no request token"))?;
    let req_secret = g(&form, "oauth_token_secret").unwrap_or_default();
    hide_values([req_token.as_str(), req_secret.as_str()]);
    log::debug!("Flickr: got a request token, opening {} in the browser", urls.authorize);
    // "delete" includes writing: Captare uploads photos and can delete them from History.
    open_url(&format!("{}?oauth_token={}&perms=delete", urls.authorize, pct(&req_token)))?;
    let tok = req_token.as_str();
    let cb = wait_for_redirect(&listener, cancel, &|q| param(q, "oauth_token") == Some(tok) || param(q, "denied") == Some(tok))?;
    // Denying access sends back `denied=<request token>` and no `oauth_token`.
    if g(&cb, "denied").as_deref() == Some(req_token.as_str()) {
        bail!("Flickr sign-in was not approved");
    }
    if g(&cb, "oauth_token").as_deref() != Some(req_token.as_str()) {
        bail!("Flickr sign-in response did not match this request");
    }
    let verifier = g(&cb, "oauth_verifier").ok_or_else(|| anyhow!("Flickr sign-in was not approved"))?;
    hide_values([verifier.as_str()]);
    log::debug!("Flickr: exchanging the approval for an access token");
    let p = oauth1_params("POST", urls.access_token, &[], key, secret, Some((&req_token, &req_secret)), &[("oauth_verifier", &verifier)]);
    let r = http.send(Request::post(urls.access_token).header("Authorization", oauth1_header(&p)), &mon)?.error_for_status()?;
    let form: Vec<(String, String)> = url::form_urlencoded::parse(r.body.as_bytes()).into_owned().collect();
    hide_values(form.iter().filter(|(k, _)| k.starts_with("oauth_token")).map(|(_, v)| v.as_str()));
    Ok(OAuth1Token {
        token: g(&form, "oauth_token").ok_or_else(|| anyhow!("Flickr: no access token"))?,
        token_secret: g(&form, "oauth_token_secret").unwrap_or_default(),
        user_nsid: g(&form, "user_nsid").unwrap_or_default(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mock::{insecure_settings, serve, Reply};

    /// A new sign-in cancels the one still waiting for the browser and gets its port.
    #[test]
    fn a_cancelled_sign_in_frees_the_port() {
        let l = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = l.local_addr().unwrap().port();
        let cancel = std::sync::Arc::new(AtomicBool::new(false));
        let c = cancel.clone();
        let first = std::thread::spawn(move || {
            let r = wait_for_redirect(&l, &c, &|_| true);
            drop(l);
            r
        });
        cancel.store(true, Ordering::SeqCst);
        bind_loopback(port).unwrap();
        assert!(crate::is_cancelled(&first.join().unwrap().unwrap_err()));
    }

    #[test]
    fn renewed_tokens_are_kept_only_for_the_sign_in_they_come_from() {
        let renewed = |used: &str, access: &str, next: &str| {
            RENEWALS.lock().unwrap().push((used.into(), access.into(), next.into()));
            Tokens { access_token: access.into(), refresh_token: Some(next.into()), expires_at: 9 }.into_secrets("box")
        };
        let signed_in = |access: &str, refresh: &str| {
            let mut s = Secrets::default();
            s.set("box.access_token", access);
            s.set("box.refresh_token", refresh);
            s
        };
        let refresh = |s: &Secrets| s.get("box.refresh_token").map(str::to_string);
        // Two renewals, one after the other, each refresh token good for one use.
        let first = renewed("own-r0", "own-a1", "own-r1");
        let second = renewed("own-r1", "own-a2", "own-r2");
        let mut s = signed_in("own-a0", "own-r0");
        store_updated(&mut s, [first.clone(), second.clone()].concat());
        assert_eq!(refresh(&s).as_deref(), Some("own-r2"));
        // The slow upload that made the first one ends last: its spent token stays out.
        assert!(store_updated(&mut s, first.clone()).is_empty());
        assert_eq!((refresh(&s).as_deref(), s.get("box.access_token")), (Some("own-r2"), Some("own-a2")));
        // The first renewal was never stored: the second one follows from it.
        let mut s = signed_in("own-a0", "own-r0");
        store_updated(&mut s, second.clone());
        assert_eq!(refresh(&s).as_deref(), Some("own-r2"));
        // Signed out during the upload: it stays that way. Other values are kept.
        let mut s = Secrets::default();
        assert_eq!(store_updated(&mut s, [second.clone(), vec![("ftp.host_key".into(), "K".into())]].concat()), ["ftp.host_key"]);
        assert!(!is_signed_in("box", &s) && refresh(&s).is_none());
        assert_eq!(s.get("ftp.host_key"), Some("K"));
        // Signed in to another account during it.
        let mut s = signed_in("other-a0", "other-r0");
        store_updated(&mut s, second);
        assert_eq!((s.get("box.access_token"), refresh(&s).as_deref()), (Some("other-a0"), Some("other-r0")));
        // A refresh token that stays the same (Google): the older access token stays out.
        let (old, new) = (renewed("same-r", "same-a1", "same-r"), renewed("same-r", "same-a2", "same-r"));
        let mut s = signed_in("same-a0", "same-r");
        store_updated(&mut s, new);
        store_updated(&mut s, old);
        assert_eq!(s.get("box.access_token"), Some("same-a2"));
    }

    #[test]
    fn oauth1_known_vector() {
        // Twitter's documented signing example.
        let params: Vec<(String, String)> = [
            ("status", "Hello Ladies + Gentlemen, a signed OAuth request!"),
            ("include_entities", "true"),
            ("oauth_consumer_key", "xvz1evFS4wEEPTGEFPHBog"),
            ("oauth_nonce", "kYjzVBB8Y0ZFabxSWbWovY3uYSQ2pTgmZeNu2VS4cg"),
            ("oauth_signature_method", "HMAC-SHA1"),
            ("oauth_timestamp", "1318622958"),
            ("oauth_token", "370773112-GmHxMAgYyLbNEtIKZeRNFsMKPR9EyMZeS9weJAEb"),
            ("oauth_version", "1.0"),
        ]
        .iter()
        .map(|(a, b)| (a.to_string(), b.to_string()))
        .collect();
        let sig = oauth1_signature(
            "POST",
            "https://api.twitter.com/1.1/statuses/update.json",
            &params,
            "kAcSOqF21Fu85e7zjz7ZN2U4ZRhfV3WpwPAoE3Z7kBw",
            "LswwdoUaIvS8ltyTt5jkRh4J50vUPVVHtR2YPi5kE",
        );
        assert_eq!(sig, "hCtSmYh+iHYCEqBWrE7C7hYmtUk=");
    }

    #[test]
    fn pkce_s256() {
        // BASE64URL(SHA256(verifier)) without padding, cross-checked with Python's hashlib.
        assert_eq!(pkce_challenge("dBjftJeZ4CVP-mB92K0uhbbsdh9qjOYBQxlwjnUMy3k"), "ywCIPzq-bg0YwLN19NbzUli5zGQuHAOmE6dzllMhSNI");
    }

    /// Full browser round trip: authorization URL → loopback redirect (state checked) →
    /// code exchange with PKCE verifier against a mock token endpoint.
    #[test]
    fn oauth2_loopback_end_to_end() {
        let (token_base, rx) = serve(1, |_| Reply::ok(r#"{"access_token":"AT","refresh_token":"RT","expires_in":3600}"#));
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let redirect = format!("http://127.0.0.1:{port}/callback");
        let browser = |u: &str| -> Result<()> {
            let url = url::Url::parse(u)?;
            let q: Vec<(String, String)> = url.query_pairs().into_owned().collect();
            let g = |k: &str| q.iter().find(|(a, _)| a == k).map(|(_, b)| b.clone()).unwrap();
            assert_eq!(g("code_challenge_method"), "S256");
            assert_eq!(g("client_id"), "CID");
            let target = format!("{}?code=THECODE&state={}", g("redirect_uri"), pct(&g("state")));
            std::thread::spawn(move || {
                // Probe that must be ignored, then the real redirect.
                let _ = ureq::get(&target.replace("/callback", "/favicon.ico")).call();
                ureq::get(&target).call().unwrap();
            });
            Ok(())
        };
        let cancel = AtomicBool::new(false);
        let t = authorize_oauth2(
            &DROPBOX,
            "https://www.dropbox.com/oauth2/authorize",
            &format!("{token_base}/token"),
            "CID",
            None,
            listener,
            &redirect,
            &insecure_settings(),
            &browser,
            &cancel,
        )
        .unwrap();
        assert_eq!(t.access_token, "AT");
        assert_eq!(t.refresh_token.as_deref(), Some("RT"));
        assert!(t.expires_at > chrono::Utc::now().timestamp());
        let req = rx.recv().unwrap();
        let body = String::from_utf8(req.body).unwrap();
        assert!(body.contains("code=THECODE") && body.contains("code_verifier=") && body.contains("grant_type=authorization_code"));
    }

    #[test]
    fn state_mismatch_is_rejected() {
        // A forged callback (wrong state) is answered with 400 and never completes the
        // flow; the sign-in keeps waiting until cancelled.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let redirect = format!("http://127.0.0.1:{port}/callback");
        let r2 = redirect.clone();
        let cancel: &'static AtomicBool = Box::leak(Box::new(AtomicBool::new(false)));
        let browser = move |_: &str| -> Result<()> {
            let t = format!("{r2}?code=X&state=forged");
            std::thread::spawn(move || {
                let r = ureq::get(&t).call();
                assert!(matches!(r, Err(ureq::Error::StatusCode(400))), "{r:?}");
                cancel.store(true, Ordering::Relaxed);
            });
            Ok(())
        };
        let err = authorize_oauth2(&BOX, "https://a/b", "http://127.0.0.1:1/t", "C", Some("S"), listener, &redirect, &insecure_settings(), &browser, cancel)
            .unwrap_err()
            .to_string();
        assert!(err.contains("cancelled"), "{err}");
    }

    #[test]
    fn form_encoded_token_reply() {
        let resp = Response { status: 200, headers: vec![], body: "access_token=abc&login=me".into(), binary: None, url: String::new(), sent_body: false };
        assert_eq!(parse_tokens(&resp).unwrap().access_token, "abc");
        let bad = Response { status: 400, headers: vec![], body: r#"{"error":"invalid_grant"}"#.into(), binary: None, url: String::new(), sent_body: false };
        let e = parse_tokens(&bad).unwrap_err();
        assert!(e.to_string().contains("invalid_grant"));
        // Refused: the same request would be refused again.
        assert!(!crate::is_retryable(&e));
        let busy = Response { status: 503, headers: vec![], body: "busy".into(), binary: None, url: String::new(), sent_body: false };
        assert!(crate::is_retryable(&parse_tokens(&busy).unwrap_err()));
    }

    #[test]
    fn flickr_denied_says_so() {
        let (base, _rx) = serve(1, |_| Reply::ok("oauth_callback_confirmed=true&oauth_token=REQ&oauth_token_secret=S"));
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let redirect = format!("http://127.0.0.1:{port}/callback");
        let r2 = redirect.clone();
        let browser = move |_: &str| -> Result<()> {
            let t = format!("{r2}?denied=REQ");
            std::thread::spawn(move || {
                let _ = ureq::get(&t).call();
            });
            Ok(())
        };
        let urls = OAuth1Urls { request_token: "", authorize: "https://a.invalid/authorize", access_token: "" };
        let urls = OAuth1Urls { request_token: Box::leak(format!("{base}/request").into_boxed_str()), ..urls };
        let cancel = AtomicBool::new(false);
        let Err(e) = flickr_authorize(urls, "K", "S", listener, &redirect, &insecure_settings(), &browser, &cancel) else { panic!("signed in") };
        assert!(e.to_string().contains("not approved"), "{e:#}");
    }

    #[test]
    fn loopback_ignores_forged_and_idle_connections() {
        use std::io::Read;
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let client = std::thread::spawn(move || {
            // An idle connection that never sends a request line.
            let _idle = TcpStream::connect(("127.0.0.1", port)).unwrap();
            // A forged callback from some other web page (wrong state, attacker text).
            let mut f = TcpStream::connect(("127.0.0.1", port)).unwrap();
            f.write_all(b"GET /callback?error=x&error_description=pwned&state=WRONG HTTP/1.1\r\n\r\n").unwrap();
            let mut resp = String::new();
            let _ = f.read_to_string(&mut resp);
            assert!(resp.starts_with("HTTP/1.1 400"), "{resp}");
            let mut ok = TcpStream::connect(("127.0.0.1", port)).unwrap();
            ok.write_all(b"GET /callback?code=C&state=GOOD HTTP/1.1\r\n\r\n").unwrap();
            let mut resp = String::new();
            let _ = ok.read_to_string(&mut resp);
            assert!(resp.contains("Signed in"));
        });
        let cancel = AtomicBool::new(false);
        let q = wait_for_redirect(&listener, &cancel, &|q| param(q, "state") == Some("GOOD")).unwrap();
        assert_eq!(param(&q, "code"), Some("C"));
        client.join().unwrap();
    }

    #[test]
    fn parse_tokens_saturates_huge_expires_in() {
        let r = crate::http::Response {
            status: 200,
            headers: vec![],
            body: format!(r#"{{"access_token":"tok","expires_in":{}}}"#, i64::MAX),
            binary: None,
            url: String::new(),
            sent_body: false,
        };
        let t = parse_tokens(&r).unwrap();
        assert_eq!(t.access_token, "tok");
        assert_eq!(t.expires_at, i64::MAX);
    }
}
