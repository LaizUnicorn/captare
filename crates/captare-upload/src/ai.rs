//! Opt-in AI image analysis ("Analyze image"): send one image plus a prompt to the
//! provider the user configured (see [`captare_core::ai_providers`]) and return the text
//! reply. [`models`] lists the models a provider has.
//!
//! Nothing is sent without an API key, except to a server on this computer or in the local
//! network. Requests go through the hardened HTTP layer (HTTPS only, plain HTTP just to
//! such a server, validated redirects, capped responses). Blocking: call from a background
//! thread.

use std::io::Cursor;
use std::sync::atomic::AtomicBool;

use anyhow::{anyhow, bail, Context, Result};
use base64::Engine;
use captare_core::ai_providers::{self as providers, Format};
use captare_core::config::{AiSettings, Secrets, UploadSettings};
use serde_json::{json, Value};
use url::Url;

use crate::http::{is_local_host, snippet, Http, Monitor, Request, Response};
use crate::sigv4;

pub mod models;

/// Longest image side sent to the provider.
pub const MAX_SIDE: u32 = 1568;
/// Encoded image size limit.
pub const MAX_BYTES: usize = 4 * 1024 * 1024;

/// An encoded image ready to send.
#[derive(Debug, Clone)]
pub struct Prepared {
    pub mime: &'static str,
    pub data: Vec<u8>,
    pub width: u32,
    pub height: u32,
}

/// Downscale to at most [`MAX_SIDE`] px and re-encode (PNG, or JPEG when the PNG would
/// exceed [`MAX_BYTES`]).
pub fn prepare_image(png: &[u8]) -> Result<Prepared> {
    let mut reader = image::ImageReader::new(std::io::Cursor::new(png)).with_guessed_format().context("cannot decode image")?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(32_768);
    limits.max_image_height = Some(32_768);
    limits.max_alloc = Some(1 << 30);
    reader.limits(limits);
    let img = reader.decode().context("cannot decode image")?;
    let (w, h) = (img.width(), img.height());
    if w == 0 || h == 0 {
        bail!("empty image");
    }
    let resized = w.max(h) > MAX_SIDE;
    let img = if resized { img.resize(MAX_SIDE, MAX_SIDE, image::imageops::FilterType::Triangle) } else { img };
    if resized {
        log::debug!("image scaled from {w}x{h} to {}x{} for the provider", img.width(), img.height());
    }
    let is_png = png.starts_with(b"\x89PNG\r\n\x1a\n");
    if !resized && is_png && png.len() <= MAX_BYTES {
        return Ok(Prepared { mime: "image/png", data: png.to_vec(), width: w, height: h });
    }
    let (width, height) = (img.width(), img.height());
    let mut out = Vec::new();
    img.write_to(&mut Cursor::new(&mut out), image::ImageFormat::Png).context("encoding PNG")?;
    if out.len() <= MAX_BYTES {
        return Ok(Prepared { mime: "image/png", data: out, width, height });
    }
    let rgb = image::DynamicImage::ImageRgb8(img.to_rgb8());
    for q in [90u8, 80, 70, 55, 40] {
        let mut jpg = Vec::new();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpg, q).encode_image(&rgb).context("encoding JPEG")?;
        log::debug!("the PNG is too large to send ({} bytes), JPEG quality {q}: {} bytes", out.len(), jpg.len());
        if jpg.len() <= MAX_BYTES {
            return Ok(Prepared { mime: "image/jpeg", data: jpg, width, height });
        }
    }
    bail!("image is too large to send even after compression")
}

/// What the user signs in to a provider with. `Debug` is left out on purpose.
#[derive(Clone, Default)]
pub struct Credentials {
    pub api_key: String,
    /// Amazon Web Services, when it isn't used with an API key.
    pub access_key: String,
    pub secret_key: String,
    /// Only with temporary access keys.
    pub session_token: String,
}

impl Credentials {
    /// The saved ones of the provider in use.
    pub fn saved(settings: &AiSettings, secrets: &Secrets) -> Credentials {
        let id = settings.provider.as_str();
        let get = |field: &str| secrets.get(&providers::secret(id, field)).unwrap_or_default().to_string();
        if uses_access_key(settings) {
            Credentials { access_key: get("access_key"), secret_key: get("secret_key"), session_token: get("session_token"), ..Default::default() }
        } else {
            Credentials { api_key: settings.api_key(secrets, id).unwrap_or_default().to_string(), ..Default::default() }
        }
    }

    /// Whether they are all there is to sign in to the provider.
    pub fn complete(&self, settings: &AiSettings) -> bool {
        if uses_access_key(settings) { !self.access_key.trim().is_empty() && !self.secret_key.trim().is_empty() } else { !self.api_key.trim().is_empty() }
    }
}

fn uses_access_key(settings: &AiSettings) -> bool {
    settings.provider == providers::AWS && settings.aws_access_key
}

/// Whether the provider can be asked without an API key: a server on this computer or in
/// the local network, or one the user added (which says so itself if it wants a key).
pub fn key_is_optional(settings: &AiSettings) -> bool {
    settings.custom(&settings.provider).is_some()
        || providers::find(&settings.provider).is_some_and(|p| p.local)
        || (settings.provider == AiSettings::OPENAI && Url::parse(settings.base_url.trim()).is_ok_and(|u| may_be_local(&u)))
}

/// Whether `url` is on this computer or, by its address or name, in the local network.
/// A name is only taken for a local one after [`local_address`] looked it up.
fn may_be_local(url: &Url) -> bool {
    is_local_host(url)
        || url.domain().is_some_and(|d| {
            let d = d.trim_end_matches('.').to_ascii_lowercase();
            !d.contains('.') || [".local", ".lan", ".home", ".home.arpa", ".internal"].iter().any(|end| d.ends_with(end))
        })
}

/// A plain `http://` address with the name of a computer in the local network
/// (`http://my-server:11434`), with the name replaced by its address, and the name for the
/// Host header. The connection then goes to the address that was checked, so a name that
/// leads to the internet is refused like every plain HTTP address there.
fn local_address(base: &str, look_up: impl Fn(&str, u16) -> Vec<std::net::IpAddr>) -> (String, Option<String>) {
    let Ok(mut url) = Url::parse(base) else { return (base.to_string(), None) };
    let Some(name) = url.domain().map(str::to_string) else { return (base.to_string(), None) };
    if url.scheme() != "http" || is_local_host(&url) || !may_be_local(&url) {
        return (base.to_string(), None);
    }
    let port = url.port_or_known_default().unwrap_or(80);
    let found = look_up(&name, port);
    let local = |ip: &std::net::IpAddr| {
        let mut u = url.clone();
        u.set_ip_host(*ip).is_ok() && is_local_host(&u)
    };
    if !found.iter().all(local) {
        return (base.to_string(), None);
    }
    let Some(ip) = found.iter().find(|ip| ip.is_ipv4()).or(found.first()).copied() else { return (base.to_string(), None) };
    let host = url.port().map_or(name.clone(), |p| format!("{name}:{p}"));
    if url.set_ip_host(ip).is_err() {
        return (base.to_string(), None);
    }
    (url.to_string().trim_end_matches('/').to_string(), Some(host))
}

fn look_up(name: &str, port: u16) -> Vec<std::net::IpAddr> {
    use std::net::ToSocketAddrs;
    match (name, port).to_socket_addrs() {
        Ok(found) => found.map(|a| a.ip()).collect(),
        Err(e) => {
            log::debug!("no address found for {name}: {e}");
            Vec::new()
        }
    }
}

/// A provider ready to be asked.
struct Client<'a> {
    settings: &'a AiSettings,
    keys: &'a Credentials,
    name: String,
    /// Without a slash at the end. Empty for Amazon Bedrock unless one was set.
    base: String,
    host: Option<String>,
    http: Http,
}

impl<'a> Client<'a> {
    fn new(settings: &'a AiSettings, keys: &'a Credentials, http: &UploadSettings) -> Result<Client<'a>> {
        let name = settings.provider_name(&settings.provider);
        if !keys.complete(settings) && !key_is_optional(settings) {
            if uses_access_key(settings) {
                bail!("no access key configured for {name}");
            }
            bail!("no API key configured for image analysis");
        }
        captare_core::logs::hide_values([keys.api_key.trim(), keys.access_key.trim(), keys.secret_key.trim(), keys.session_token.trim()].into_iter().filter(|k| !k.is_empty()));
        let base = if settings.base_url.trim().is_empty() { AiSettings::default_base_url(&settings.provider) } else { settings.base_url.trim() };
        if base.is_empty() && settings.format() != Format::Converse {
            bail!("no address configured for {name}");
        }
        let (base, host) = local_address(base.trim_end_matches('/'), look_up);
        // The API key goes with every request: never over plain http to the internet, even
        // with "Allow insecure HTTP" on (a local server such as Ollama still works). A model
        // that thinks, or runs on this computer, can take minutes to answer.
        let http = Http::new(&UploadSettings { allow_insecure_http: false, timeout_secs: http.timeout_secs.max(600), ..http.clone() })?;
        Ok(Client { settings, keys, name, base, host, http })
    }

    fn send(&self, req: Request) -> Result<Response> {
        let cancel = AtomicBool::new(false);
        let noop = |_: u64, _: u64| {};
        let req = req.header("Accept", "application/json");
        let req = match &self.host {
            Some(h) => req.header("Host", h.clone()),
            None => req,
        };
        self.http.send(req, &Monitor { progress: &noop, cancel: &cancel }).map_err(|e| {
            let local = Url::parse(&self.base).is_ok_and(|u| is_local_host(&u));
            if local && format!("{e:#}").contains("io:") { e.context(format!("no answer from {}: is its server running?", self.name)) } else { e }
        })
    }

    /// The API key as most providers take it.
    fn bearer(&self, req: Request) -> Request {
        match self.keys.api_key.trim() {
            "" => req,
            key if self.settings.provider == providers::MICROSOFT => req.header("api-key", key),
            key => req.header("Authorization", format!("Bearer {key}")),
        }
    }

    fn anthropic(&self, req: Request) -> Request {
        let req = req.header("anthropic-version", "2023-06-01");
        match self.keys.api_key.trim() {
            "" => req,
            key => req.header("x-api-key", key),
        }
    }

    /// Where the OpenAI-style requests go. Microsoft shows a resource's address in several
    /// forms; all of them lead to the same place.
    fn openai_base(&self) -> String {
        if self.settings.provider == providers::MICROSOFT { format!("{}/openai/v1", self.azure_resource()) } else { self.base.clone() }
    }

    fn azure_resource(&self) -> &str {
        ["/openai", "/anthropic", "/models", "/api/projects"].iter().filter_map(|part| self.base.find(part)).min().map_or(self.base.as_str(), |at| &self.base[..at])
    }

    fn anthropic_base(&self) -> String {
        if self.settings.provider == providers::MICROSOFT {
            // Claude is only at the resource's newer address (rewrite only the host suffix).
            let res = self.azure_resource();
            if let Some(prefix) = res.strip_suffix(".openai.azure.com") {
                return format!("{prefix}.services.ai.azure.com/anthropic");
            }
            if let Ok(mut u) = Url::parse(res)
                && let Some(h) = u.host_str().and_then(|h| h.strip_suffix(".openai.azure.com")).map(|p| format!("{p}.services.ai.azure.com"))
                && u.set_host(Some(&h)).is_ok()
            {
                return format!("{}/anthropic", u.as_str().trim_end_matches('/'));
            }
            return format!("{res}/anthropic");
        }
        self.base.strip_suffix("/v1").unwrap_or(&self.base).to_string()
    }

    /// A request to Amazon Bedrock, signed or with the API key. `service` is the first part
    /// of its host name, `path` starts with a slash and has no encoded characters.
    fn bedrock(&self, service: &str, path: &[&str], query: &[(&str, &str)], body: Option<&Value>) -> Result<Request> {
        let region = self.settings.aws_region.trim();
        if region.is_empty() || !region.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-') {
            bail!("{region:?} is not an AWS region (they look like us-east-1)");
        }
        let origin = if self.base.is_empty() { format!("https://{service}.{region}.amazonaws.com") } else { self.base.clone() };
        let path: String = path.iter().map(|p| format!("/{}", sigv4::uri_encode(p, false))).collect();
        let q: Vec<String> = query.iter().map(|(k, v)| format!("{}={}", sigv4::uri_encode(k, false), sigv4::uri_encode(v, false))).collect();
        let url = format!("{origin}{path}{}{}", if q.is_empty() { "" } else { "?" }, q.join("&"));
        let bytes = body.map(|b| b.to_string().into_bytes()).unwrap_or_default();
        let req = if body.is_some() { Request::post(&url).header("Content-Type", "application/json").body(crate::http::Body::Bytes(bytes.clone())) } else { Request::get(&url) };
        if !uses_access_key(self.settings) {
            return Ok(self.bearer(req));
        }
        let parsed = Url::parse(&url)?;
        let host = parsed.host_str().unwrap_or_default().to_string() + &parsed.port().map(|p| format!(":{p}")).unwrap_or_default();
        let now = chrono::Utc::now();
        let date = now.format("%Y%m%dT%H%M%SZ").to_string();
        let token = self.keys.session_token.trim();
        let mut signed = vec![("host", host.as_str()), ("x-amz-date", date.as_str())];
        if !token.is_empty() {
            signed.push(("x-amz-security-token", token));
        }
        let creds = sigv4::Credentials { access_key: self.keys.access_key.trim(), secret_key: self.keys.secret_key.trim(), region, service: "bedrock" };
        let method = if body.is_some() { "POST" } else { "GET" };
        // Every service but S3 signs the path encoded once more than it is sent.
        let auth = sigv4::authorization(&creds, method, &sigv4::uri_encode(&path, true), query, &signed, &sigv4::sha256_hex(&bytes), now);
        let req = req.header("x-amz-date", date.clone()).header("Authorization", auth);
        Ok(if token.is_empty() { req } else { req.header("x-amz-security-token", token) })
    }

    fn question(&self, format: Format, model: &str, prompt: &str, img: &Image, limit: Limit) -> Result<Request> {
        let data_url = || format!("data:{};base64,{}", img.mime, img.base64);
        let max = limit.tokens;
        Ok(match format {
            Format::Chat => {
                let mut body = json!({
                    "model": model,
                    "messages": [{
                        "role": "user",
                        "content": [
                            {"type": "text", "text": prompt},
                            {"type": "image_url", "image_url": {"url": data_url()}},
                        ],
                    }],
                });
                body[limit.field()] = max.into();
                self.bearer(Request::post(format!("{}/chat/completions", self.openai_base()))).json(&body)
            }
            Format::Responses => {
                let body = json!({
                    "model": model,
                    "max_output_tokens": max,
                    // Otherwise the provider keeps the picture and the answer for a while.
                    "store": false,
                    "input": [{
                        "role": "user",
                        "content": [
                            {"type": "input_text", "text": prompt},
                            {"type": "input_image", "image_url": data_url()},
                        ],
                    }],
                });
                self.bearer(Request::post(format!("{}/responses", self.openai_base()))).json(&body)
            }
            Format::Messages => {
                let body = json!({
                    "model": model,
                    "max_tokens": max,
                    "messages": [{
                        "role": "user",
                        "content": [
                            {"type": "image", "source": {"type": "base64", "media_type": img.mime, "data": img.base64}},
                            {"type": "text", "text": prompt},
                        ],
                    }],
                });
                self.anthropic(Request::post(format!("{}/v1/messages", self.anthropic_base()))).json(&body)
            }
            Format::Gemini => {
                let body = json!({
                    "contents": [{
                        "role": "user",
                        "parts": [
                            {"text": prompt},
                            {"inlineData": {"mimeType": img.mime, "data": img.base64}},
                        ],
                    }],
                    "generationConfig": {"maxOutputTokens": max},
                });
                let model = sigv4::uri_encode(model.strip_prefix("models/").unwrap_or(model), false);
                self.google(Request::post(format!("{}/v1beta/models/{model}:generateContent", self.base))).json(&body)
            }
            Format::Converse => {
                let body = json!({
                    "messages": [{
                        "role": "user",
                        "content": [
                            {"image": {"format": img.mime.trim_start_matches("image/"), "source": {"bytes": img.base64}}},
                            {"text": prompt},
                        ],
                    }],
                    "inferenceConfig": {"maxTokens": max},
                });
                self.bedrock("bedrock-runtime", &["model", model, "converse"], &[], Some(&body))?
            }
        })
    }

    fn google(&self, req: Request) -> Request {
        req.header("x-goog-api-key", self.keys.api_key.trim())
    }

    /// Say what an error answer means for the user, with the provider's own words.
    fn error(&self, resp: &Response, model: &str) -> anyhow::Error {
        let said = message(&resp.body);
        let low = said.to_lowercase();
        let has = |words: &[&str]| words.iter().any(|w| low.contains(w));
        let (name, status) = (&self.name, resp.status);
        let what = match status {
            _ if has(&["api key not valid", "api_key_invalid", "invalid api key", "incorrect api key", "security token included in the request is invalid"]) => format!("{name} does not accept the API key"),
            401 => format!("{name} does not accept the API key"),
            402 => format!("the {name} account has no credit left"),
            403 => format!("{name} does not allow this key to use the model {model:?}"),
            429 if has(&["quota", "credit", "billing", "balance"]) => format!("the {name} account has reached its quota or has no credit left"),
            429 => format!("{name} gets too many requests from this account right now, try again in a moment"),
            400 | 404 | 422 if !model.is_empty() && low.contains("model") && has(&["not exist", "not found", "invalid model", "unknown model", "model identifier is invalid", "not_found", "deprecated", "shut down", "retired", "end of its life"]) => {
                format!("{name} does not have the model {model:?} (any more), choose another one")
            }
            400 | 404 | 415 | 422 if has(&["image", "vision", "multimodal", "multi-modal"]) && has(&["support", "not accept", "cannot", "can't", "only text", "text only", "no endpoints"]) => {
                format!("the model {model:?} can't read pictures, choose another one")
            }
            404 if model.is_empty() => format!("{name} has no list of its models at this address"),
            404 => format!("{name} does not have the model {model:?}, or the address is wrong"),
            413 => format!("the picture is too large for {name}"),
            500.. => format!("{name} has a problem at the moment, try again later"),
            _ => format!("{name} refused the request"),
        };
        anyhow!("{what} (HTTP {status}: {said})")
    }
}

struct Image {
    mime: &'static str,
    base64: String,
}

#[derive(Clone, Copy)]
struct Limit {
    tokens: u32,
    /// Use the newer name of the field, which some models insist on and others don't know.
    completion: bool,
}

impl Limit {
    fn field(self) -> &'static str {
        if self.completion { "max_completion_tokens" } else { "max_tokens" }
    }
}

/// The provider's own words in an error answer.
fn message(body: &str) -> String {
    let v: Value = serde_json::from_str(body).unwrap_or_default();
    let v = if v.is_array() { &v[0] } else { &v };
    ["/error/message", "/message", "/Message", "/error", "/detail", "/detail/0/msg", "/title"]
        .iter()
        .find_map(|p| v.pointer(p)?.as_str())
        .map(snippet)
        .filter(|m| !m.is_empty())
        .unwrap_or_else(|| snippet(body))
}

/// Models that think before they answer, which uses up tokens too. For the ones not
/// recognised here a second try gets more of them.
fn thinks(settings: &AiSettings, model: &str) -> bool {
    let m = model.to_ascii_lowercase();
    match settings.provider.as_str() {
        providers::OPENAI | AiSettings::ANTHROPIC | providers::GOOGLE | providers::META | providers::XAI | providers::DEEPSEEK => true,
        // Some of their models refuse a limit that is higher than their own.
        providers::AWS | providers::MICROSOFT => ["claude-", "gpt-5", "gpt-6", "grok", "kimi", "muse", "nova-2"].iter().any(|t| m.contains(t)),
        _ => false,
    }
}

/// Describe `png` with the configured provider. `prompt` falls back to the configured /
/// default prompt when empty.
pub fn describe_image(settings: &AiSettings, keys: &Credentials, http_settings: &UploadSettings, png: &[u8], prompt: &str) -> Result<String> {
    let client = Client::new(settings, keys, http_settings)?;
    let prompt = [prompt, settings.prompt.as_str(), AiSettings::DEFAULT_PROMPT].into_iter().find(|p| !p.trim().is_empty()).unwrap_or_default();
    let model = if settings.model.trim().is_empty() { AiSettings::default_model(&settings.provider) } else { settings.model.trim() };
    if model.is_empty() {
        bail!("no model chosen for {}", client.name);
    }
    let answer = settings.max_tokens.clamp(1, 32_000);
    let more = answer.saturating_add(settings.thinking_tokens.min(64_000));
    let mut limit = Limit { tokens: if thinks(settings, model) { more } else { answer }, completion: matches!(settings.provider.as_str(), providers::META | providers::MICROSOFT) };
    let img = prepare_image(png)?;
    let start = std::time::Instant::now();
    log::info!(
        "asking {} ({}) with model {model}: {}x{} {} of {} bytes, prompt of {} characters, at most {} tokens",
        settings.provider,
        if client.base.is_empty() { settings.aws_region.clone() } else { crate::http::redact_url(&client.base) },
        img.width,
        img.height,
        img.mime,
        img.data.len(),
        prompt.chars().count(),
        limit.tokens
    );
    let img = Image { mime: img.mime, base64: base64::engine::general_purpose::STANDARD.encode(&img.data) };

    let microsoft = settings.provider == providers::MICROSOFT;
    let mut format = if microsoft && model.to_ascii_lowercase().contains("claude") { Format::Messages } else { settings.format() };
    let mut renamed = false;
    loop {
        let resp = client.send(client.question(format, model, prompt, &img, limit)?)?;
        if !resp.is_success() {
            let said = message(&resp.body);
            if resp.status == 400 && format == Format::Chat && !renamed && said.contains(limit.field()) {
                renamed = true;
                limit.completion = !limit.completion;
                log::info!("the model wants {} instead, asking again", limit.field());
                continue;
            }
            let e = client.error(&resp, model);
            // Some of Microsoft's models only have the newer of the two interfaces, and a
            // deployment's name doesn't tell which model it is.
            if microsoft && format == Format::Chat && matches!(resp.status, 400 | 404 | 405) {
                log::info!("no answer from Chat Completions (HTTP {}), trying the Responses API", resp.status);
                format = Format::Responses;
                continue;
            }
            return Err(e);
        }
        let Ok(v) = serde_json::from_str::<Value>(&resp.body) else { bail!("invalid JSON response: {}", snippet(&resp.body)) };
        let a = Answer::read(format, &v);
        log::info!(
            "answer of {} characters in {} ms (ended by {}; tokens: {} in, {} out)",
            a.text.chars().count(),
            start.elapsed().as_millis(),
            if a.end.is_empty() { "unknown" } else { &a.end },
            a.tokens.0.map_or("?".into(), |n| n.to_string()),
            a.tokens.1.map_or("?".into(), |n| n.to_string())
        );
        if !a.text.is_empty() {
            return Ok(a.text);
        }
        if a.ran_out() {
            if limit.tokens < more {
                log::info!("all tokens were used for thinking, asking again with at most {more}");
                limit.tokens = more;
                continue;
            }
            bail!("the model used all its {} tokens for thinking and wrote no answer; ask for less, choose another model or raise ai.thinking_tokens", limit.tokens);
        }
        if a.refused() {
            bail!("{} declined to describe this picture{}", client.name, if a.why.is_empty() { String::new() } else { format!(": {}", snippet(&a.why)) });
        }
        bail!("the AI provider returned no text: {}", snippet(&resp.body));
    }
}

/// What an answer says, whichever way it is written.
#[derive(Default)]
struct Answer {
    text: String,
    /// Why it ended, in the provider's word.
    end: String,
    /// The reason given when there is no text.
    why: String,
    tokens: (Option<u64>, Option<u64>),
}

impl Answer {
    fn read(format: Format, v: &Value) -> Answer {
        let str = |p: &str| v.pointer(p).and_then(Value::as_str).unwrap_or_default().to_string();
        let num = |p: &str| v.pointer(p).and_then(Value::as_u64);
        // The text of a list of parts, those of `kind` when it is set.
        let parts = |list: &Value, kind: &str| -> Vec<String> {
            list.as_array().into_iter().flatten().filter(|p| kind.is_empty() || p["type"] == kind).filter(|p| p["thought"] != true).filter_map(|p| p["text"].as_str()).map(str::to_string).collect()
        };
        let mut a = match format {
            Format::Chat => {
                let content = &v["choices"][0]["message"]["content"];
                let text = content.as_str().map(str::to_string).unwrap_or_else(|| {
                    content
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter(|p| p["thought"] != true && !matches!(p["type"].as_str(), Some("thinking" | "reasoning")))
                        .filter_map(|p| p["text"].as_str())
                        .collect::<Vec<_>>()
                        .join("\n")
                });
                Answer {
                    text,
                    end: str("/choices/0/finish_reason"),
                    why: str("/choices/0/message/refusal"),
                    tokens: (num("/usage/prompt_tokens"), num("/usage/completion_tokens")),
                }
            }
            Format::Responses => {
                let said = |kind: &str, field: &str| -> Vec<String> {
                    let output = v["output"].as_array().into_iter().flatten().filter(|o| o["type"] == "message");
                    output.flat_map(|o| o["content"].as_array().into_iter().flatten()).filter(|p| p["type"] == kind).filter_map(|p| p[field].as_str()).map(str::to_string).collect()
                };
                let why = said("refusal", "refusal").join("\n");
                Answer {
                    text: said("output_text", "text").join("\n"),
                    end: Some(str("/incomplete_details/reason")).filter(|r| !r.is_empty()).unwrap_or_else(|| if why.is_empty() { str("/status") } else { "refusal".into() }),
                    why: if why.is_empty() { str("/error/message") } else { why },
                    tokens: (num("/usage/input_tokens"), num("/usage/output_tokens")),
                }
            }
            Format::Messages => Answer {
                text: parts(&v["content"], "text").join("\n"),
                end: str("/stop_reason"),
                why: str("/stop_details/explanation"),
                tokens: (num("/usage/input_tokens"), num("/usage/output_tokens")),
            },
            Format::Gemini => Answer {
                text: parts(&v["candidates"][0]["content"]["parts"], "").concat(),
                end: Some(str("/promptFeedback/blockReason")).filter(|r| !r.is_empty()).map(|r| format!("blocked: {r}")).unwrap_or_else(|| str("/candidates/0/finishReason")),
                why: str("/candidates/0/finishMessage"),
                tokens: (num("/usageMetadata/promptTokenCount"), num("/usageMetadata/candidatesTokenCount")),
            },
            Format::Converse => Answer {
                text: parts(&v["output"]["message"]["content"], "").join("\n"),
                end: str("/stopReason"),
                why: String::new(),
                tokens: (num("/usage/inputTokens"), num("/usage/outputTokens")),
            },
        };
        a.text = a.text.trim().to_string();
        a
    }

    fn ran_out(&self) -> bool {
        matches!(self.end.as_str(), "length" | "max_tokens" | "max_output_tokens" | "MAX_TOKENS" | "model_context_window_exceeded")
    }

    fn refused(&self) -> bool {
        let known = ["refusal", "content_filter", "content_filtered", "guardrail_intervened", "SAFETY", "IMAGE_SAFETY", "PROHIBITED_CONTENT", "BLOCKLIST", "RECITATION", "SPII"];
        known.contains(&self.end.as_str()) || self.end.starts_with("blocked") || !self.why.is_empty()
    }
}

#[cfg(test)]
mod provider_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mock::{insecure_settings, serve, Reply};

    fn key(k: &str) -> Credentials {
        Credentials { api_key: k.into(), ..Default::default() }
    }

    fn png(w: u32, h: u32) -> Vec<u8> {
        let img = image::RgbaImage::from_fn(w, h, |x, y| image::Rgba([(x % 256) as u8, (y % 256) as u8, 128, 255]));
        let mut out = Vec::new();
        image::DynamicImage::ImageRgba8(img).write_to(&mut Cursor::new(&mut out), image::ImageFormat::Png).unwrap();
        out
    }

    #[test]
    fn small_images_pass_through_and_large_ones_shrink() {
        let small = png(20, 10);
        let p = prepare_image(&small).unwrap();
        assert_eq!((p.mime, p.data.len()), ("image/png", small.len()));
        let p = prepare_image(&png(3000, 1000)).unwrap();
        assert_eq!((p.width, p.height), (1568, 523));
        assert!(p.data.len() <= MAX_BYTES);
    }

    #[test]
    fn openai_request_shape() {
        let (base, rx) = serve(1, |_| Reply::ok(r#"{"choices":[{"message":{"role":"assistant","content":"A red square."}}]}"#));
        let s = AiSettings { base_url: format!("{base}/v1/"), model: "m1".into(), max_tokens: 50, ..Default::default() };
        let out = describe_image(&s, &key("sk-test"), &insecure_settings(), &png(4, 4), "What is it?").unwrap();
        assert_eq!(out, "A red square.");
        let r = rx.recv().unwrap();
        assert_eq!(r.method, "POST");
        assert_eq!(r.path, "/v1/chat/completions");
        assert_eq!(r.header("authorization"), Some("Bearer sk-test"));
        let v: serde_json::Value = serde_json::from_slice(&r.body).unwrap();
        assert_eq!(v["model"], "m1");
        assert_eq!(v["max_tokens"], 50);
        let content = &v["messages"][0]["content"];
        assert_eq!(content[0]["text"], "What is it?");
        assert_eq!(content[1]["type"], "image_url");
        assert!(content[1]["image_url"]["url"].as_str().unwrap().starts_with("data:image/png;base64,iVBOR"));
    }

    #[test]
    fn anthropic_request_shape() {
        let (base, rx) = serve(1, |_| Reply::ok(r#"{"content":[{"type":"text","text":"Line 1"},{"type":"text","text":"Line 2"}],"stop_reason":"end_turn"}"#));
        let s = AiSettings { provider: AiSettings::ANTHROPIC.into(), base_url: base.clone(), model: "claude-x".into(), ..Default::default() };
        let out = describe_image(&s, &key("key-1"), &insecure_settings(), &png(4, 4), "").unwrap();
        assert_eq!(out, "Line 1\nLine 2");
        let r = rx.recv().unwrap();
        assert_eq!(r.path, "/v1/messages");
        assert_eq!(r.header("x-api-key"), Some("key-1"));
        assert_eq!(r.header("anthropic-version"), Some("2023-06-01"));
        assert!(r.header("authorization").is_none());
        let v: serde_json::Value = serde_json::from_slice(&r.body).unwrap();
        // 800 for the answer, the rest for thinking.
        assert_eq!(v["max_tokens"], 8800);
        let content = &v["messages"][0]["content"];
        assert_eq!(content[0]["type"], "image");
        assert_eq!(content[0]["source"]["type"], "base64");
        assert_eq!(content[0]["source"]["media_type"], "image/png");
        assert_eq!(content[1]["text"], AiSettings::DEFAULT_PROMPT);
    }

    #[test]
    fn errors_and_safety() {
        let (base, _rx) = serve(1, |_| Reply { status: 401, headers: vec![], body: r#"{"error":{"message":"invalid x-api-key"}}"#.into() });
        let s = AiSettings { provider: AiSettings::ANTHROPIC.into(), base_url: base, ..Default::default() };
        let e = describe_image(&s, &key("bad"), &insecure_settings(), &png(2, 2), "").unwrap_err();
        assert!(format!("{e:#}").contains("invalid x-api-key"));
        // No key → nothing sent; plain http refused by default.
        assert!(describe_image(&AiSettings::default(), &key(" "), &insecure_settings(), &png(2, 2), "").is_err());
        let s = AiSettings { base_url: "http://example.invalid/v1".into(), ..Default::default() };
        let e = describe_image(&s, &key("k"), &UploadSettings::default(), &png(2, 2), "").unwrap_err();
        assert!(format!("{e:#}").contains("insecure"));
    }
}
