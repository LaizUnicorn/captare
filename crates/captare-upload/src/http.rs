//! Hardened HTTP layer on top of `ureq`.
//!
//! * Only `https://` (or `http://` when explicitly allowed) URLs are accepted.
//! * Redirects are followed manually (max [`MAX_REDIRECTS`]) so every hop is validated;
//!   credentials are dropped when a redirect changes origin.
//! * Response bodies are capped at [`MAX_RESPONSE`] bytes.
//! * Upload progress is reported and uploads can be cancelled.
//! * Error and log messages never contain header values, URL query strings or path parts
//!   that look like keys.

use std::io::{self, Read};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Context, Result};
use ureq::http;
use url::Url;

use crate::multipart::Multipart;
use crate::transfer::{self, PartFile, Steady};

pub const MAX_REDIRECTS: u32 = 5;
pub const MAX_RESPONSE: u64 = 8 * 1024 * 1024;
/// Requests with a larger body are transfers: limited by time without progress, not by
/// their total time (see [`Http::new`]).
const TRANSFER_SIZE: u64 = 256 * 1024;
/// The TLS crypto for every connection Captare makes (uploads, AI, updates, downloads,
/// FTPS, SMTP): aws-lc-rs, which offers the hybrid post-quantum key exchange
/// X25519MLKEM768 first and falls back to X25519 when a server can't do it yet. One
/// shared instance, so ureq reuses its TLS setup.
pub fn tls_provider() -> std::sync::Arc<rustls::crypto::CryptoProvider> {
    static PROVIDER: std::sync::OnceLock<std::sync::Arc<rustls::crypto::CryptoProvider>> = std::sync::OnceLock::new();
    PROVIDER.get_or_init(|| std::sync::Arc::new(rustls::crypto::aws_lc_rs::default_provider())).clone()
}

/// ureq's TLS settings using [`tls_provider`]; every agent must use this.
pub fn tls_config() -> ureq::tls::TlsConfig {
    ureq::tls::TlsConfig::builder().provider(ureq::tls::TlsProvider::Rustls).unversioned_rustls_crypto_provider(tls_provider()).build()
}

pub const USER_AGENT: &str = concat!("Captare/", env!("CARGO_PKG_VERSION"), " (+https://github.com/LaizUnicorn/captare)");

/// Headers whose values must never appear in logs or errors, besides those with "token",
/// "secret" or "key" in their name.
const SENSITIVE_HEADERS: &[&str] = &["authorization", "proxy-authorization", "cookie"];

pub fn is_sensitive_header(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    SENSITIVE_HEADERS.contains(&n.as_str()) || n.contains("token") || n.contains("secret") || n.contains("key")
}

/// Headers kept when a redirect changes origin; everything else may be a credential.
const CROSS_ORIGIN_HEADERS: &[&str] =
    &["accept", "accept-language", "content-type", "content-length", "content-range", "content-disposition", "range", "user-agent"];

fn is_cross_origin_safe_header(name: &str) -> bool {
    let n = name.trim().to_ascii_lowercase();
    CROSS_ORIGIN_HEADERS.contains(&n.as_str())
}

/// Whether `url` points at this machine or the local network (loopback, private and
/// link-local addresses, `localhost`): plain http there never crosses the internet, so
/// it needs no "Allow Insecure HTTP" (local AI servers, LAN self-hosting).
pub fn is_local_host(url: &Url) -> bool {
    match url.host() {
        Some(url::Host::Ipv4(a)) => a.is_loopback() || a.is_private() || a.is_link_local(),
        Some(url::Host::Ipv6(a)) => {
            if let Some(v4) = a.to_ipv4_mapped() {
                return v4.is_loopback() || v4.is_private() || v4.is_link_local();
            }
            let s0 = a.segments()[0];
            a.is_loopback() || (s0 & 0xfe00) == 0xfc00 || (s0 & 0xffc0) == 0xfe80
        }
        Some(url::Host::Domain(d)) => {
            let d = d.trim_end_matches('.').to_ascii_lowercase();
            d == "localhost" || d.ends_with(".localhost")
        }
        None => false,
    }
}

fn is_non_public_v4(a: std::net::Ipv4Addr) -> bool {
    let oct = a.octets();
    let is_cgnat = oct[0] == 100 && (oct[1] & 0xc0) == 64;
    let is_reserved = oct[0] >= 240;
    let is_this_net = oct[0] == 0;
    a.is_loopback() || a.is_private() || a.is_link_local() || a.is_unspecified() || a.is_broadcast() || a.is_multicast() || is_cgnat || is_reserved || is_this_net
}

fn is_benchmark_v4(a: std::net::Ipv4Addr) -> bool {
    let oct = a.octets();
    oct[0] == 198 && (oct[1] == 18 || oct[1] == 19)
}

fn is_non_public_ip(ip: std::net::IpAddr, literal: bool) -> bool {
    match ip.to_canonical() {
        std::net::IpAddr::V4(a) => is_non_public_v4(a) || (literal && is_benchmark_v4(a)),
        std::net::IpAddr::V6(a) => {
            let seg = a.segments();
            let s0 = seg[0];
            let is_nat64 = seg[0] == 0x0064 && seg[1] == 0xff9b && seg[2] == 0 && seg[3] == 0 && seg[4] == 0 && seg[5] == 0;
            if is_nat64 {
                let embedded = std::net::Ipv4Addr::from(((seg[6] as u32) << 16) | (seg[7] as u32));
                return is_non_public_v4(embedded) || (literal && is_benchmark_v4(embedded));
            }
            a.is_loopback() || a.is_unspecified() || a.is_multicast() || (s0 & 0xfe00) == 0xfc00 || (s0 & 0xffc0) == 0xfe80
        }
    }
}

/// Whether `host` (name or address, IPv6 with or without brackets) is this machine.
pub fn is_loopback_host(host: &str) -> bool {
    let h = host.trim().trim_start_matches('[').trim_end_matches(']').trim_end_matches('.').to_ascii_lowercase();
    h == "localhost" || h.ends_with(".localhost") || h.parse::<std::net::IpAddr>().is_ok_and(|a| a.to_canonical().is_loopback())
}

/// Test copies (`captare_core::paths::test_home`) connect only to this machine; anything
/// else is refused unless `CAPTARE_TEST_ALLOW_NET=1` says the test means it.
pub fn guard_test_host(host: &str) -> Result<()> {
    if captare_core::paths::is_test_copy() && !is_loopback_host(host) && std::env::var("CAPTARE_TEST_ALLOW_NET").as_deref() != Ok("1") {
        bail!("test copy: refusing to connect to {host} (only this machine; set CAPTARE_TEST_ALLOW_NET=1 to allow)");
    }
    Ok(())
}

/// Refuse loopback, private, link-local, CGNAT, unspecified, broadcast and multicast addresses
/// (and DNS names that resolve to them, unless a proxy is configured so hostnames don't leak).
pub fn check_public(url: &Url, has_proxy: bool) -> Result<()> {
    if is_local_host(url) {
        bail!("refusing to download from a local or private address");
    }
    match url.host() {
        Some(url::Host::Ipv4(a)) => {
            if is_non_public_v4(a) || is_benchmark_v4(a) {
                bail!("refusing to download from a local or private address");
            }
            return Ok(());
        }
        Some(url::Host::Ipv6(a)) => {
            if is_non_public_ip(std::net::IpAddr::V6(a), true) {
                bail!("refusing to download from a local or private address");
            }
            return Ok(());
        }
        Some(url::Host::Domain(host)) => {
            if has_proxy {
                return Ok(());
            }
            let port = url.port_or_known_default().unwrap_or(80);
            let addrs = std::net::ToSocketAddrs::to_socket_addrs(&(host, port)).map_err(|e| anyhow::anyhow!("cannot resolve {host}: {e}"))?;
            for addr in addrs {
                if is_non_public_ip(addr.ip(), false) {
                    bail!("refusing to download from a local or private address");
                }
            }
        }
        None => bail!("URL has no host"),
    }
    Ok(())
}

/// Validate and parse a URL for outgoing requests.
pub fn validate_url(raw: &str, allow_insecure: bool) -> Result<Url> {
    let url = check_url(raw, allow_insecure)?;
    guard_test_host(url.host_str().unwrap_or_default())?;
    Ok(url)
}

/// [`validate_url`] for a link that is only passed on (to shorten or share it), not
/// connected to: a test copy may shorten any link, its shortener is what must be local.
pub fn check_url(raw: &str, allow_insecure: bool) -> Result<Url> {
    let url = Url::parse(raw.trim()).map_err(|e| anyhow!("invalid URL {}: {e}", redact_url(raw)))?;
    match url.scheme() {
        "https" => {}
        "http" if allow_insecure || is_local_host(&url) => {}
        "http" => bail!(
            "refusing insecure http:// URL {} (enable \"Allow Insecure HTTP\" to permit it)",
            redact_url(raw)
        ),
        s => bail!("unsupported URL scheme {s:?}"),
    }
    if url.host_str().is_none_or(str::is_empty) {
        bail!("URL has no host");
    }
    if !url.username().is_empty() || url.password().is_some() {
        bail!("credentials embedded in URLs are not allowed; use the uploader's auth settings");
    }
    Ok(url)
}

/// Resolve and validate a redirect `Location` relative to `from`.
pub fn check_redirect(from: &Url, location: &str, allow_insecure: bool) -> Result<Url> {
    let next = from.join(location).map_err(|_| anyhow!("invalid redirect target"))?;
    let next = validate_url(next.as_str(), allow_insecure).context("redirect rejected")?;
    if from.scheme() == "https" && next.scheme() != "https" {
        bail!("refusing redirect from https to {}", next.scheme());
    }
    Ok(next)
}

/// Strip query, fragment, userinfo and keys in the path from a URL for display.
pub fn redact_url(raw: &str) -> String {
    match Url::parse(raw) {
        Ok(mut u) => {
            let had_query = u.query().is_some();
            if !u.cannot_be_a_base() {
                let path = mask_path(u.host_str().unwrap_or_default(), u.path());
                u.set_path(&path);
            }
            u.set_query(None);
            u.set_fragment(None);
            let _ = u.set_username("");
            let _ = u.set_password(None);
            let mut s = u.to_string();
            if had_query {
                s.push_str("?…");
            }
            s
        }
        Err(_) => {
            let cut = raw.find(['?', '#']).unwrap_or(raw.len());
            let mut s: String = mask_path("", &raw[..cut]).chars().take(200).collect();
            if cut < raw.len() {
                s.push_str("?…");
            }
            s
        }
    }
}

/// `path` without the segments that are keys (webhooks, bot tokens) or look like one
/// (upload sessions, ids of unlisted files).
fn mask_path(host: &str, path: &str) -> String {
    let (mut rest, mut next) = (false, false);
    let mut out = Vec::new();
    for seg in path.split('/') {
        let low = seg.to_ascii_lowercase();
        let bot = low.strip_prefix("bot").is_some_and(|b| b.starts_with(|c: char| c.is_ascii_digit()));
        out.push(if !seg.is_empty() && (rest || next || bot || looks_like_key(seg)) { "[hidden]" } else { seg });
        rest |= low.starts_with("webhook")
            || matches!(low.as_str(), "hook" | "hooks" | "token" | "key" | "apikey" | "api_key" | "secret")
            || (low == "services" && host == "hooks.slack.com");
        next = (low == "videos" && host.ends_with("streamable.com")) || (low == "items" && host == "graph.microsoft.com");
    }
    out.join("/")
}

/// A long random-looking path segment; file names, words and dates are not.
fn looks_like_key(seg: &str) -> bool {
    let seg = seg.replace("%20", "-");
    if seg.len() < 16 || !seg.chars().all(|c| c.is_ascii_alphanumeric() || "_-:=~+!.%".contains(c)) {
        return false;
    }
    if seg.rsplit_once('.').is_some_and(|(_, ext)| (1..=5).contains(&ext.len()) && ext.chars().all(|c| c.is_ascii_alphanumeric())) {
        return false;
    }
    let digits = seg.chars().filter(char::is_ascii_digit).count();
    let mixed_case = seg.contains(|c: char| c.is_ascii_lowercase()) && seg.contains(|c: char| c.is_ascii_uppercase());
    // `Captures-2026-12`: every piece is a word or a number.
    let readable = seg
        .split(|c: char| !c.is_ascii_alphanumeric())
        .all(|p| p.chars().all(|c| c.is_ascii_digit()) || p.chars().all(|c| c.is_ascii_alphabetic()));
    if readable {
        return seg.len() >= 32 && mixed_case && !seg.contains(['-', '_', '.']);
    }
    digits >= 3 || mixed_case || seg.len() >= 32
}

/// What went wrong with a connection, in words that tell the usual causes apart.
pub(crate) fn io_problem(e: &io::Error) -> &'static str {
    if let Some(inner) = e.get_ref() {
        if let Some(t) = inner.downcast_ref::<rustls::Error>() {
            return tls_problem(t);
        }
        if let Some(u) = inner.downcast_ref::<ureq::Error>() {
            return http_problem(u);
        }
    }
    use io::ErrorKind::*;
    match e.kind() {
        ConnectionRefused => "connection refused",
        TimedOut | WouldBlock => "timeout",
        ConnectionReset | ConnectionAborted | BrokenPipe | UnexpectedEof | NotConnected => "connection lost",
        HostUnreachable | NetworkUnreachable | NetworkDown => "network unreachable",
        PermissionDenied => "blocked by the system or a firewall",
        // Windows' name lookup errors; the others only have a text.
        _ if matches!(e.raw_os_error(), Some(11001..=11004)) || e.to_string().contains("lookup address") => "name not found (DNS)",
        _ => "input/output error",
    }
}

fn tls_problem(e: &rustls::Error) -> &'static str {
    match e {
        rustls::Error::InvalidCertificate(_) | rustls::Error::NoCertificatesPresented => "certificate problem",
        _ => "TLS problem",
    }
}

fn http_problem(e: &ureq::Error) -> &'static str {
    match e {
        ureq::Error::Io(e) => io_problem(e),
        ureq::Error::HostNotFound => "name not found (DNS)",
        ureq::Error::Timeout(_) => "timeout",
        ureq::Error::ConnectionFailed => "connection failed",
        ureq::Error::Tls(_) => "TLS problem",
        ureq::Error::Rustls(e) => tls_problem(e),
        ureq::Error::InvalidProxyUrl | ureq::Error::ConnectProxyFailed(_) => "proxy problem",
        _ => "request problem",
    }
}

/// [`http_problem`] with the whole chain of causes.
fn describe_error(e: &ureq::Error) -> String {
    let mut s = format!("{}: {}", http_problem(e), sanitize_error(&e.to_string()));
    let mut cause = match e {
        ureq::Error::Io(e) => {
            s.push_str(&format!(" ({:?})", e.kind()));
            std::error::Error::source(e)
        }
        _ => None,
    };
    while let Some(c) = cause {
        let text = sanitize_error(&c.to_string());
        if !s.contains(&text) {
            s.push_str(&format!(": {text}"));
        }
        cause = c.source();
    }
    s
}

/// Key names of a JSON answer (two levels), never its values.
pub(crate) fn json_shape(body: &str) -> Option<String> {
    use serde_json::Value;
    fn shape(v: &Value, depth: u8) -> String {
        match v {
            Value::Object(m) if depth < 2 => {
                let mut keys: Vec<String> = m
                    .iter()
                    .take(20)
                    .map(|(k, v)| {
                        // Anything but a plain name may be content.
                        let plain = k.len() <= 40 && !looks_like_key(k) && k.chars().all(|c| c.is_ascii_alphanumeric() || "_-.@$".contains(c));
                        let inner = if matches!(v, Value::Object(_) | Value::Array(_)) { shape(v, depth + 1) } else { String::new() };
                        format!("{}{inner}", if plain { k } else { "…" })
                    })
                    .collect();
                if m.len() > 20 {
                    keys.push(format!("{} more", m.len() - 20));
                }
                format!("{{{}}}", keys.join(", "))
            }
            Value::Object(_) => "{…}".into(),
            Value::Array(a) => format!("[{}]", a.len()),
            Value::String(_) => "text".into(),
            _ => "value".into(),
        }
    }
    if body.len() > 256 * 1024 || !body.trim_start().starts_with(['{', '[']) {
        return None;
    }
    serde_json::from_str::<Value>(body).ok().map(|v| shape(&v, 0))
}

/// Answer headers that explain a refusal.
fn useful_headers<'a>(headers: impl Iterator<Item = (&'a str, &'a str)>) -> String {
    let mut out = String::new();
    for (k, v) in headers {
        let k = k.to_ascii_lowercase();
        let id = matches!(k.as_str(), "x-request-id" | "request-id" | "x-amz-request-id" | "x-amz-id-2" | "x-ms-request-id" | "x-dropbox-request-id" | "cf-ray" | "x-goog-request-id");
        let v = match k.as_str() {
            // Only the scheme: the rest can hold a nonce.
            "www-authenticate" | "proxy-authenticate" => v.split([' ', ',']).next().unwrap_or_default(),
            "server" | "retry-after" | "allow" | "via" | "x-ms-error-code" | "cf-mitigated" => v,
            _ if id || k.starts_with("x-ratelimit") || k.starts_with("ratelimit") || k.starts_with("x-rate-limit") => v,
            _ => continue,
        };
        out.push_str(&format!(", {k}: {}", snippet(v)));
    }
    out
}

fn log_answer(call: &Call, host: &str, status: u16, headers: &[(String, String)], body: &[u8]) {
    // Every answer in the log: refusals and server errors as warnings, with what the
    // server said (secrets taken out); the details of the rest when asked for.
    let ms = call.start.elapsed().as_millis();
    if status >= 400 {
        log::warn!(
            "#{}: {host} answered HTTP {status} after {ms} ms{}: {}",
            call.id,
            useful_headers(headers.iter().map(|(k, v)| (k.as_str(), v.as_str()))),
            sanitize_error(&snippet(&String::from_utf8_lossy(body)))
        );
        return;
    }
    log::info!("#{}: {host} answered HTTP {status} after {ms} ms, {} bytes", call.id, body.len());
    if !log::log_enabled!(log::Level::Debug) {
        return;
    }
    let get = |name: &str| headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str());
    let mut s = format!("#{}: HTTP {status} after {} ms, {} bytes", call.id, call.start.elapsed().as_millis(), body.len());
    if let Some(ct) = get("content-type") {
        s.push_str(&format!(" of {}", snippet(ct)));
    }
    if (200..300).contains(&status) {
        if let Some(shape) = std::str::from_utf8(body).ok().and_then(json_shape) {
            s.push_str(&format!(", keys {shape}"));
        }
    } else {
        s.push_str(&useful_headers(headers.iter().map(|(k, v)| (k.as_str(), v.as_str()))));
        s.push_str(&format!(": {}", sanitize_error(&snippet(&String::from_utf8_lossy(body)))));
    }
    log::debug!("{s}");
}

/// Request body. Re-creatable so 307/308 redirects can replay it.
#[derive(Clone)]
pub enum Body {
    Empty,
    Bytes(Vec<u8>),
    /// Raw file contents streamed from disk, from this byte on.
    File(PathBuf, u64),
    Multipart(Multipart),
}

#[derive(Clone)]
pub struct Request {
    pub method: http::Method,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Body,
    /// See [`Request::any_result_page`].
    result_page: bool,
    /// The longest answer that is read.
    max_answer: u64,
}

impl Request {
    pub fn new(method: http::Method, url: impl Into<String>) -> Request {
        Request { method, url: url.into(), headers: Vec::new(), body: Body::Empty, result_page: false, max_answer: MAX_RESPONSE }
    }
    pub fn get(url: impl Into<String>) -> Request {
        Request::new(http::Method::GET, url)
    }
    pub fn post(url: impl Into<String>) -> Request {
        Request::new(http::Method::POST, url)
    }
    pub fn put(url: impl Into<String>) -> Request {
        Request::new(http::Method::PUT, url)
    }
    pub fn delete(url: impl Into<String>) -> Request {
        Request::new(http::Method::DELETE, url)
    }
    pub fn patch(url: impl Into<String>) -> Request {
        Request::new(http::Method::PATCH, url)
    }
    pub fn header(mut self, k: impl Into<String>, v: impl Into<String>) -> Request {
        self.headers.push((k.into(), v.into()));
        self
    }
    pub fn body(mut self, b: Body) -> Request {
        self.body = b;
        self
    }
    pub fn form(self, fields: &[(&str, &str)]) -> Request {
        let body = url::form_urlencoded::Serializer::new(String::new()).extend_pairs(fields).finish();
        self.header("Content-Type", "application/x-www-form-urlencoded").body(Body::Bytes(body.into_bytes()))
    }
    pub fn json(self, v: &serde_json::Value) -> Request {
        self.header("Content-Type", "application/json").body(Body::Bytes(v.to_string().into_bytes()))
    }
    pub fn multipart(self, m: Multipart) -> Request {
        let ct = m.content_type();
        self.header("Content-Type", ct).body(Body::Multipart(m))
    }
    /// A 301, 302 or 303 answer leads to the page with the result, whatever the method
    /// (custom uploaders). Otherwise only a POST is taken to be done by then: a PUT or
    /// DELETE sent to another page (a sign-in, say) has stored or deleted nothing.
    pub fn any_result_page(mut self) -> Request {
        self.result_page = true;
        self
    }
    /// Take an answer of up to `max` bytes, instead of [`MAX_RESPONSE`].
    pub fn up_to(mut self, max: u64) -> Request {
        self.max_answer = max;
        self
    }
    /// Whether a redirect with `status` ends in a GET of the new address.
    fn becomes_get(&self, status: u16) -> bool {
        matches!(status, 301..=303) && (self.result_page || matches!(self.method, http::Method::GET | http::Method::POST))
    }
    /// Whether this request may be repeated as it is at the address a redirect with `status` names.
    fn may_move(&self, status: u16, same_origin: bool) -> bool {
        match self.method.as_str() {
            "GET" | "HEAD" | "POST" => true,
            // These store and remove nothing (a folder's address without the last slash).
            "MKCOL" | "PROPFIND" => same_origin,
            _ => self.result_page || (matches!(status, 307 | 308) && same_origin),
        }
    }
    fn has_header(&self, name: &str) -> bool {
        self.headers.iter().any(|(k, _)| k.eq_ignore_ascii_case(name))
    }
}

#[derive(Debug, Clone)]
pub struct Response {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: String,
    /// The body when it is not text, see [`Response::bytes`].
    pub(crate) binary: Option<Vec<u8>>,
    /// Final URL after redirects.
    pub url: String,
    /// The request sent a body (it was not a GET or HEAD): a 2xx answer to it may mean
    /// something is stored by now, see [`Response::unusable`].
    pub sent_body: bool,
}

impl Response {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }
    pub fn is_success(&self) -> bool {
        (200..300).contains(&self.status)
    }
    /// The body as it was sent.
    pub fn bytes(&self) -> &[u8] {
        self.binary.as_deref().unwrap_or(self.body.as_bytes())
    }
    /// The body as JSON. When it is not JSON and the status is an error, the error is an
    /// [`crate::HttpStatus`], so a 4xx answer is not tried again (see [`crate::is_retryable`]).
    pub fn json(&self) -> Result<serde_json::Value> {
        serde_json::from_str(&self.body).map_err(|e| {
            if self.is_success() {
                self.unusable(format!("invalid JSON response ({e})"))
            } else {
                crate::HttpStatus { status: self.status, message: format!("server returned HTTP {}: {}", self.status, snippet(&self.body)) }.into()
            }
        })
    }
    /// The error `message` about a 2xx answer that can't be used, with the answer's start.
    /// After a request that sent something (an upload) it is an [`crate::UnusableAnswer`]:
    /// the file may be stored already, so another try or a fallback destination would store
    /// a second copy. After a GET it stays a plain error.
    pub fn unusable(&self, message: String) -> anyhow::Error {
        if self.sent_body && self.is_success() {
            crate::UnusableAnswer::new(message, &self.body).into()
        } else {
            anyhow!("{message}: {}", snippet(&self.body))
        }
    }
    /// Error unless 2xx, with a short body snippet for diagnostics.
    pub fn error_for_status(self) -> Result<Response> {
        if self.is_success() {
            Ok(self)
        } else {
            Err(crate::HttpStatus { status: self.status, message: format!("server returned HTTP {}: {}", self.status, snippet(&self.body)) }.into())
        }
    }
}

/// First 300 chars of a body, single line.
pub fn snippet(s: &str) -> String {
    let t: String = s.trim().chars().take(300).map(|c| if c.is_control() { ' ' } else { c }).collect();
    if s.trim().chars().count() > 300 { format!("{t}…") } else { t }
}

/// The "Upload Timeout" setting: how long a connection may make no progress.
pub(crate) fn stall_timeout(settings: &captare_core::config::UploadSettings) -> Duration {
    Duration::from_secs(settings.timeout_secs.clamp(5, 3600))
}

/// One request for the log: its number tells requests running side by side apart.
struct Call {
    id: u64,
    start: Instant,
    /// Redirected after a POST: the address can be the link to what was uploaded.
    result_link: bool,
}

impl Call {
    fn new() -> Call {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        Call { id: NEXT.fetch_add(1, Ordering::Relaxed), start: Instant::now(), result_link: false }
    }

    fn shown(&self, url: &Url) -> String {
        if self.result_link { format!("{}://{}/…", url.scheme(), url.host_str().unwrap_or_default()) } else { redact_url(url.as_str()) }
    }
}

pub struct Http {
    agent: ureq::Agent,
    timeout: Duration,
    /// How often a download that broke off goes on ("Retry Failed Uploads").
    retries: u32,
    pub allow_insecure: bool,
}

/// Callbacks for progress/cancellation.
pub struct Monitor<'a> {
    pub progress: &'a (dyn Fn(u64, u64) + Sync),
    pub cancel: &'a AtomicBool,
}

impl Http {
    /// The timeout limits each read and write and the wait for the answer, so a large file
    /// takes as long as it needs while it moves. Small API calls get it as their total
    /// time too (see `send_once`).
    pub fn new(settings: &captare_core::config::UploadSettings) -> Result<Http> {
        Http::with_timeout(settings, stall_timeout(settings))
    }

    fn with_timeout(settings: &captare_core::config::UploadSettings, timeout: Duration) -> Result<Http> {
        let mut b = ureq::Agent::config_builder()
            .timeout_per_read(Some(timeout))
            .timeout_per_write(Some(timeout))
            .timeout_recv_response(Some(timeout))
            .timeout_resolve(Some(Duration::from_secs(20)))
            .timeout_connect(Some(Duration::from_secs(20)))
            .max_redirects(0)
            .http_status_as_error(false)
            // WebDAV needs MKCOL / PROPFIND.
            .allow_non_standard_methods(true)
            .user_agent(USER_AGENT)
            .tls_config(tls_config())
            // Not `https_only`: every URL and redirect hop goes through `validate_url`
            // (redirects are followed by hand), which also allows http to local hosts.
            .https_only(false);
        if let Some(p) = settings.proxy.as_deref().filter(|p| !p.trim().is_empty()) {
            let proxy = ureq::Proxy::new(p.trim()).map_err(|e| anyhow!("invalid proxy: {e}"))?;
            b = b.proxy(Some(proxy));
        }
        Ok(Http { agent: b.build().into(), timeout, retries: settings.retries.min(5), allow_insecure: settings.allow_insecure_http })
    }

    pub fn send(&self, req: Request, mon: &Monitor) -> Result<Response> {
        let sent_body = !matches!(req.body, Body::Empty) && !matches!(req.method, http::Method::GET | http::Method::HEAD);
        let max = req.max_answer;
        self.send_with(req, mon, false, |resp, url, call| {
            let mut resp = resp;
            let status = resp.status().as_u16();
            let headers = header_list(&resp);
            let bytes = resp
                .body_mut()
                .with_config()
                .limit(max)
                .read_to_vec()
                .map_err(|e| {
                    log::warn!("#{}: HTTP {status}, reading the answer failed after {} ms: {}", call.id, call.start.elapsed().as_millis(), describe_error(&e));
                    let message = format!("reading response failed: {}", sanitize_error(&e.to_string()));
                    if sent_body {
                        // The server may already have stored the body even though its answer
                        // was lost. Retrying or trying a fallback could store a duplicate.
                        crate::UnusableAnswer::new(format!("{message}; the upload may have been stored"), "").into()
                    } else {
                        anyhow!(message)
                    }
                })?;
            log_answer(call, url.host_str().unwrap_or_default(), status, &headers, &bytes);
            let (body, binary) = match String::from_utf8(bytes) {
                Ok(s) => (s, None),
                Err(e) => (String::from_utf8_lossy(e.as_bytes()).into_owned(), Some(e.into_bytes())),
            };
            Ok(Response { status, headers, body, binary, url: url.to_string(), sent_body })
        })
    }

    /// Send `req` (following validated redirects) and stream a successful body into
    /// `dest`, failing when it exceeds `max` bytes. Progress is reported while reading.
    /// The file is written to a temporary sibling first and only renamed when all of it is
    /// there. When the connection is lost it goes on where it stopped, or from the start
    /// when the server can't do that or its file is another one by then.
    pub fn download(&self, req: Request, mon: &Monitor, dest: &std::path::Path, max: u64) -> Result<u64> {
        let start = Instant::now();
        let mut part = PartFile::create(dest, max)?;
        let mut whole = Whole::default();
        let mut tries = 0;
        loop {
            // Not compressed on the way: the size and the place to go on are the file's own.
            let mut r = req.clone().header("Accept-Encoding", "identity");
            if part.written > 0 {
                r = r.header("Range", format!("bytes={}-", part.written)).header("If-Range", whole.etag.clone());
            }
            let got = self.send_with(r, mon, true, |resp, url, call| receive(resp, url, call, &mut part, &mut whole, mon));
            let Err(e) = got else { break };
            if tries >= self.retries || mon.cancel.load(Ordering::Relaxed) || !crate::is_retryable(&e) {
                return Err(e);
            }
            tries += 1;
            if !whole.can_go_on() {
                part.restart()?;
            }
            log::warn!("the download stopped, going on from byte {} ({tries}/{}): {e:#}", part.written, self.retries);
            transfer::pause(tries, mon.cancel)?;
        }
        let n = part.commit()?;
        log::debug!("downloaded {n} bytes to {} ({} ms)", dest.display(), start.elapsed().as_millis());
        Ok(n)
    }

    fn send_with<R>(
        &self,
        mut req: Request,
        mon: &Monitor,
        download: bool,
        mut finish: impl FnMut(http::Response<ureq::Body>, &Url, &Call) -> Result<R>,
    ) -> Result<R> {
        let mut call = Call::new();
        let mut url = validate_url(&req.url, self.allow_insecure)?;
        let origin = url.origin();
        for _hop in 0..=MAX_REDIRECTS {
            if mon.cancel.load(Ordering::Relaxed) {
                log::debug!("#{}: cancelled before sending", call.id);
                return Err(crate::Cancelled("upload cancelled").into());
            }
            let resp = self.send_once(&req, &url, mon, download, &call)?;
            let status = resp.status().as_u16();
            // Without an address it is an answer like any other (S3 explains a wrong region so).
            let location = resp.headers().get("location").and_then(|v| v.to_str().ok()).map(str::to_string);
            if matches!(status, 301 | 302 | 303 | 307 | 308)
                && let Some(loc) = location
            {
                call.result_link |= !matches!(req.method, http::Method::GET | http::Method::HEAD);
                let to = url.join(&loc).map_or_else(|_| "an invalid address".to_string(), |u| call.shown(&u));
                log::debug!("#{}: HTTP {status} after {} ms, redirect to {to}", call.id, call.start.elapsed().as_millis());
                let next = check_redirect(&url, &loc, self.allow_insecure)?;
                if next.origin() != origin {
                    // Never leak credentials to another origin: custom auth headers
                    // (`.sxcu` can name them anything) are dropped by allowlist, and a
                    // request body (which may carry API keys in form fields, and the
                    // user's file) is never replayed to a different host.
                    if matches!(status, 307 | 308) && !matches!(req.body, Body::Empty) {
                        bail!("refusing to resend the request body to another host ({})", redact_url(next.as_str()));
                    }
                    let dropped: Vec<&str> = req.headers.iter().map(|(k, _)| k.as_str()).filter(|k| !is_cross_origin_safe_header(k)).collect();
                    if !dropped.is_empty() {
                        log::debug!("#{}: another host, headers dropped: {}", call.id, dropped.join(", "));
                    }
                    req.headers.retain(|(k, _)| is_cross_origin_safe_header(k));
                }
                if !req.becomes_get(status) && !req.may_move(status, next.origin() == origin) {
                    bail!("the server sent the {} request on to {} (HTTP {status}); if that is its address now, change it in the destination's settings", req.method, redact_url(next.as_str()));
                }
                if req.becomes_get(status) {
                    if req.method != http::Method::GET {
                        log::debug!("#{}: the redirect turns {} into GET without a body", call.id, req.method);
                    }
                    req.method = http::Method::GET;
                    req.body = Body::Empty;
                    req.headers.retain(|(k, _)| !k.eq_ignore_ascii_case("content-type") && !k.eq_ignore_ascii_case("content-length"));
                }
                url = next;
                continue;
            }
            return finish(resp, &url, &call);
        }
        bail!("too many redirects")
    }

    /// The proxy `url` is reached through, without its sign-in.
    fn proxy_for(&self, url: &Url) -> Option<String> {
        let p = self.agent.config().proxy()?;
        if url.as_str().parse::<http::Uri>().is_ok_and(|u| p.is_no_proxy(&u)) {
            return None;
        }
        let from = if p.is_from_env() { " from the system" } else { "" };
        Some(format!("{:?} proxy {}:{}{from}", p.protocol(), p.host(), p.port()))
    }

    fn log_request(&self, req: &Request, url: &Url, len: u64, call: &Call) {
        if !log::log_enabled!(log::Level::Debug) {
            return;
        }
        let body = match &req.body {
            Body::Empty => "no body".to_string(),
            Body::Bytes(_) => format!("{len} bytes"),
            Body::File(p, _) => format!("{len} bytes from {}", p.display()),
            Body::Multipart(m) => format!("{len} bytes of multipart ({})", m.names().join(", ")),
        };
        let headers: Vec<String> = req
            .headers
            .iter()
            .map(|(k, v)| if k.eq_ignore_ascii_case("content-type") { format!("{k} {}", v.split(';').next().unwrap_or_default()) } else { k.clone() })
            .collect();
        let headers = if headers.is_empty() { "none".to_string() } else { headers.join(", ") };
        let proxy = self.proxy_for(url).unwrap_or_else(|| "no proxy".into());
        log::debug!("#{}: {} {}, {body}, headers: {headers}; {proxy}", call.id, req.method, call.shown(url));
    }

    fn send_once(&self, req: &Request, url: &Url, mon: &Monitor, download: bool, call: &Call) -> Result<http::Response<ureq::Body>> {
        let mut b = http::Request::builder().method(req.method.clone()).uri(url.as_str());
        for (k, v) in &req.headers {
            // Sending again can't fix a bad header: refused, so it is not tried again.
            let name = http::HeaderName::from_bytes(k.trim().as_bytes()).map_err(|_| crate::Refused(format!("invalid header name {k:?}")))?;
            b = b.header(name, header_value(k, v)?);
        }
        let (reader, len): (Option<Box<dyn Read + Send>>, u64) = match &req.body {
            Body::Empty => (None, 0),
            Body::Bytes(v) => (Some(Box::new(io::Cursor::new(v.clone()))), v.len() as u64),
            Body::File(p, from) => {
                let f = Steady::open_at(p, *from).with_context(|| format!("cannot open {}", p.display()))?;
                let len = f.left();
                (Some(Box::new(f)), len)
            }
            Body::Multipart(m) => {
                let (r, len) = m.reader()?;
                (Some(r), len)
            }
        };
        self.log_request(req, url, len, call);
        let mut sent = 0;
        // A download has no total limit at all, an upload only for its (short) answer.
        let total = (!download && len <= TRANSFER_SIZE).then_some(self.timeout);
        let answer = (!download).then_some(self.timeout);
        let result = match reader {
            None => {
                let r = b.body(()).map_err(|e| anyhow!("invalid request: {e}"))?;
                self.agent.run(self.agent.configure_request(r).timeout_global(total).timeout_recv_body(answer).build())
            }
            Some(reader) => {
                if !req.has_header("content-length") {
                    b = b.header("Content-Length", len.to_string());
                }
                let mut pr = ProgressReader { inner: reader, sent: 0, total: len, mon_progress: mon.progress, cancel: mon.cancel };
                let body = ureq::SendBody::from_reader(&mut pr);
                let r = b.body(body).map_err(|e| anyhow!("invalid request: {e}"))?;
                let result = self.agent.run(self.agent.configure_request(r).timeout_global(total).timeout_recv_body(answer).build());
                sent = pr.sent;
                result
            }
        };
        // "Stop all uploads" while the answer was awaited: a request that sent nothing (a
        // step before or after the upload, a status poll) stops here. An answer to one that
        // sent something is kept: the file may be stored, and the answer has its link.
        if result.is_ok() && len == 0 && mon.cancel.load(Ordering::Relaxed) {
            log::debug!("#{}: answered after {} ms, but the upload was stopped meanwhile", call.id, call.start.elapsed().as_millis());
            return Err(crate::Cancelled("upload cancelled").into());
        }
        result.map_err(|e| {
            let ms = call.start.elapsed().as_millis();
            if mon.cancel.load(Ordering::Relaxed) {
                log::info!("#{}: cancelled after {ms} ms, {sent} of {len} bytes sent", call.id);
                crate::Cancelled("upload cancelled").into()
            } else {
                let via = self.proxy_for(url).map(|p| format!(", through the {p}")).unwrap_or_default();
                log::warn!("#{}: {} failed after {ms} ms, {sent} of {len} bytes sent{via}: {}", call.id, url.host_str().unwrap_or_default(), describe_error(&e));
                let message = format!("request to {} failed: {}", redact_url(url.as_str()), sanitize_error(&e.to_string()));
                if !download && sent > 0 {
                    // Bytes were handed to the transport, so the server may have received
                    // the complete upload even though no answer arrived. Do not retry or
                    // fall back: either could create a second server-side copy.
                    crate::UnusableAnswer::new(format!("{message}; the upload may have been stored"), "").into()
                } else {
                    anyhow!(message)
                }
            }
        })
    }
}

/// `v` as a header value. Header values are ASCII (servers read other bytes each their own
/// way), so a file name or text with other characters is encoded: a JSON value (Dropbox's
/// API arguments, a custom uploader's metadata) gets them as `\uXXXX`, which is the same
/// JSON, anything else percent-encoded, as names in headers usually are. Line breaks and
/// other control characters can't be sent: refused, as another try can't fix them.
fn header_value(name: &str, v: &str) -> Result<http::HeaderValue> {
    let v = v.trim();
    let json = (v.starts_with('{') || v.starts_with('[')) && serde_json::from_str::<serde::de::IgnoredAny>(v).is_ok();
    // In JSON, a control character above ASCII goes as `\uXXXX` like any other.
    if v.chars().any(|c| c.is_control() && c != '\t' && (c.is_ascii() || !json)) {
        return Err(crate::Refused(format!("the value of header {name:?} has a line break or another control character")).into());
    }
    let mut out = String::with_capacity(v.len());
    for c in v.chars() {
        if c.is_ascii() {
            out.push(c);
        } else if json {
            let mut buf = [0u16; 2];
            for u in c.encode_utf16(&mut buf) {
                out.push_str(&format!("\\u{u:04x}"));
            }
        } else {
            let mut buf = [0u8; 4];
            for b in c.encode_utf8(&mut buf).bytes() {
                out.push_str(&format!("%{b:02X}"));
            }
        }
    }
    http::HeaderValue::from_str(&out).map_err(|_| crate::Refused(format!("invalid value for header {name:?}")).into())
}

fn header_list(resp: &http::Response<ureq::Body>) -> Vec<(String, String)> {
    resp.headers()
        .iter()
        .map(|(k, v)| (k.as_str().to_string(), String::from_utf8_lossy(v.as_bytes()).into_owned()))
        .collect()
}

/// A download of `size` bytes does not fit in the `max` bytes there is room for.
pub(crate) fn no_room(size: u64, max: u64) -> anyhow::Error {
    let mb = |n: u64| n.div_ceil(1 << 20);
    // Refused: another try finds no more room.
    crate::Refused(format!("not enough free disk space: the file has {} MB, there is room for {} MB", mb(size), max >> 20)).into()
}

/// The file a download is about, as its first answer told.
#[derive(Default)]
struct Whole {
    /// Its size (0: unknown).
    size: u64,
    /// Names exactly these bytes (empty: the server gave no such name).
    etag: String,
}

impl Whole {
    /// Whether what is here can be told to belong to the rest that comes later.
    fn can_go_on(&self) -> bool {
        self.size > 0 && !self.etag.is_empty()
    }
}

/// Where the part of a 206 answer starts, and the size of the whole file:
/// `bytes 100-199/200`.
fn content_range(v: &str) -> Option<(u64, u64)> {
    let (range, size) = v.trim().strip_prefix("bytes")?.trim_start().split_once('/')?;
    let (from, to) = range.split_once('-')?;
    let (from, to, size) = (from.trim().parse().ok()?, to.trim().parse::<u64>().ok()?, size.trim().parse().ok()?);
    (to.checked_add(1) == Some(size)).then_some((from, size))
}

/// Add the body of `resp` to `part`: all of the file, or the rest of it when that was asked for.
fn receive(mut resp: http::Response<ureq::Body>, url: &Url, call: &Call, part: &mut PartFile, whole: &mut Whole, mon: &Monitor) -> Result<()> {
    let status = resp.status().as_u16();
    let get = |name: &str| resp.headers().get(name).and_then(|v| v.to_str().ok()).map(|v| v.trim().to_string());
    // A weak one (`W/"…"`) names files that are only alike.
    let etag = get("etag").filter(|e| e.starts_with('"')).unwrap_or_default();
    if status == 206 {
        let rest = get("content-range").as_deref().and_then(content_range);
        if part.written == 0 || rest != Some((part.written, whole.size)) || (!etag.is_empty() && etag != whole.etag) {
            // Other bytes than those asked for: never put together with what is here.
            *whole = Whole::default();
            bail!("the server sent another part of the file than the one asked for");
        }
        log::debug!("#{}: going on from byte {} of {}", call.id, part.written, whole.size);
    } else if (200..300).contains(&status) {
        // The whole file, also when only the rest was asked for.
        part.restart()?;
        let size = get("content-length").and_then(|v| v.parse::<u64>().ok()).unwrap_or(0);
        log::debug!("#{}: HTTP {status} after {} ms, downloading {size} bytes (0: size unknown), room for {}", call.id, call.start.elapsed().as_millis(), part.max());
        if size > part.max() {
            return Err(no_room(size, part.max()));
        }
        *whole = Whole { size, etag };
    } else {
        let headers = header_list(&resp);
        let body = resp.body_mut().with_config().limit(64 * 1024).read_to_vec().unwrap_or_default();
        log_answer(call, url.host_str().unwrap_or_default(), status, &headers, &body);
        let message = format!("server returned HTTP {status}: {}", snippet(&String::from_utf8_lossy(&body)));
        if status == 416 && part.written > 0 {
            // There is no such rest: from the start.
            *whole = Whole::default();
            bail!(message);
        }
        return Err(crate::HttpStatus { status, message }.into());
    }
    fill(part, resp.into_body().into_reader(), whole.size, mon.progress, mon.cancel)
}

/// Write all `reader` gives into `part`, which then has `total` bytes (0 = unknown).
fn fill(part: &mut PartFile, mut reader: impl Read, total: u64, progress: &(dyn Fn(u64, u64) + Sync), cancel: &AtomicBool) -> Result<()> {
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err(crate::Cancelled("download cancelled").into());
        }
        let n = match reader.read(&mut buf) {
            Ok(0) => return part.complete(total),
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => {
                log::debug!("download stopped after {} of {total} bytes: {}", part.written, io_problem(&e));
                return Err(anyhow!("download failed: {}", sanitize_error(&e.to_string())));
            }
        };
        part.write(&buf[..n])?;
        progress(part.written, total.max(part.written));
    }
}

/// Stream `reader` into `dest` (via a `.part` sibling renamed on success), at most `max`
/// bytes, reporting progress against `total` (0 = unknown) and honouring `cancel`.
pub fn copy_capped(
    reader: impl Read,
    dest: &std::path::Path,
    max: u64,
    total: u64,
    progress: &(dyn Fn(u64, u64) + Sync),
    cancel: &AtomicBool,
) -> Result<u64> {
    let mut part = PartFile::create(dest, max)?;
    fill(&mut part, reader, total, progress, cancel)?;
    part.commit()
}

/// Remove anything that looks like a URL query from an error string.
fn sanitize_error(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for word in s.split(' ') {
        if !out.is_empty() {
            out.push(' ');
        }
        if word.starts_with("http://") || word.starts_with("https://") {
            out.push_str(&redact_url(word));
        } else {
            out.push_str(word);
        }
    }
    out
}

struct ProgressReader<'a> {
    inner: Box<dyn Read + Send>,
    sent: u64,
    total: u64,
    mon_progress: &'a (dyn Fn(u64, u64) + Sync),
    cancel: &'a AtomicBool,
}

impl Read for ProgressReader<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.cancel.load(Ordering::Relaxed) {
            return Err(io::Error::other("upload cancelled"));
        }
        let n = self.inner.read(buf)?;
        self.sent += n as u64;
        (self.mon_progress)(self.sent, self.total);
        Ok(n)
    }
}

/// Percent-encode everything except RFC 3986 unreserved characters.
pub fn pct(s: &str) -> String {
    let mut out = String::with_capacity(s.len() * 3);
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(b as char),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    /// One connection whose request head is read before `f` gets it.
    fn raw_server(f: impl FnOnce(std::net::TcpStream) + Send + 'static) -> String {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/", l.local_addr().unwrap());
        std::thread::spawn(move || {
            let (mut s, _) = l.accept().unwrap();
            let mut head = Vec::new();
            let mut b = [0u8; 1];
            while !head.ends_with(b"\r\n\r\n") && s.read(&mut b).unwrap_or(0) == 1 {
                head.push(b[0]);
            }
            f(s);
        });
        url
    }

    /// `len` bytes of answer, one every 200 ms.
    fn drip(mut s: std::net::TcpStream, len: usize) {
        use std::io::Write;
        let _ = s.write_all(format!("HTTP/1.1 200 OK\r\nContent-Length: {len}\r\nConnection: close\r\n\r\n").as_bytes());
        for _ in 0..len {
            std::thread::sleep(Duration::from_millis(200));
            if s.write_all(b"x").is_err() {
                return;
            }
        }
    }

    #[test]
    fn transfers_are_limited_by_stalls_not_total_time() {
        let http = Http::with_timeout(&crate::mock::insecure_settings(), Duration::from_secs(1)).unwrap();
        let cancel = AtomicBool::new(false);
        let mon = Monitor { progress: &|_, _| {}, cancel: &cancel };

        // 64 MiB, the first half taken at 1 MiB per 100 ms: over three times the timeout,
        // always moving. The rest is read at once: the system can buffer over 30 MiB, and
        // the wait for the answer starts when all of it is handed over.
        const LEN: usize = 64 << 20;
        let url = raw_server(|mut s| {
            use std::io::Write;
            let mut buf = vec![0u8; 1 << 20];
            for i in 0..64 {
                s.read_exact(&mut buf).unwrap();
                if i < 32 {
                    std::thread::sleep(Duration::from_millis(100));
                }
            }
            s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok").unwrap();
        });
        let start = std::time::Instant::now();
        let r = http.send(Request::post(url).body(Body::Bytes(vec![7; LEN])), &mon).unwrap();
        assert_eq!(r.body, "ok");
        assert!(start.elapsed() > Duration::from_secs(2), "the test must outlast the timeout");

        // A slow download goes on too.
        let dir = tempfile::tempdir().unwrap();
        let n = http.download(Request::get(raw_server(|s| drip(s, 10))), &mon, &dir.path().join("f"), 100).unwrap();
        assert_eq!(n, 10);

        // A small API call has a total limit, and silence ends any request.
        let start = std::time::Instant::now();
        assert!(http.send(Request::get(raw_server(|s| drip(s, 60))), &mon).is_err());
        let silent = raw_server(|mut s| {
            let _ = io::copy(&mut s, &mut io::sink());
        });
        assert!(http.send(Request::post(silent).body(Body::Bytes(vec![7; 1 << 20])), &mon).is_err());
        assert!(start.elapsed() < Duration::from_secs(8), "{:?}", start.elapsed());
    }

    /// A server for a file of 100,000 bytes that hangs up after `cut` bytes of the first
    /// answer; `rest` answers what comes after that. Returns the requested ranges.
    fn broken_download(etag: &'static str, rest: fn(&str, &[u8]) -> Vec<u8>) -> (Result<Vec<u8>>, Vec<String>) {
        use std::io::{BufRead, Write};
        let data: Vec<u8> = (0..100_000u32).map(|i| (i % 251) as u8).collect();
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/", l.local_addr().unwrap());
        let (sent, body) = (data.clone(), std::sync::Arc::new(Mutex::new(Vec::new())));
        let asked = body.clone();
        std::thread::spawn(move || {
            for (i, s) in l.incoming().map_while(Result::ok).enumerate() {
                let mut s = s;
                let mut range = String::new();
                for line in std::io::BufReader::new(s.try_clone().unwrap()).lines().map_while(Result::ok) {
                    if line.is_empty() {
                        break;
                    }
                    if let Some((k, v)) = line.split_once(": ")
                        && k.eq_ignore_ascii_case("range")
                    {
                        range = v.to_string();
                    }
                }
                asked.lock().unwrap().push(range.clone());
                if i == 0 {
                    let _ = s.write_all(format!("HTTP/1.1 200 OK\r\nContent-Length: 100000\r\n{etag}Connection: close\r\n\r\n").as_bytes());
                    let _ = s.write_all(&sent[..40_000]);
                } else {
                    let _ = s.write_all(&rest(&range, &sent));
                }
            }
        });
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("f.bin");
        let settings = captare_core::config::UploadSettings { retries: 2, ..crate::mock::insecure_settings() };
        let cancel = AtomicBool::new(false);
        let r = Http::new(&settings).unwrap().download(Request::get(url), &Monitor { progress: &|_, _| {}, cancel: &cancel }, &dest, 1 << 20);
        let r = r.map(|n| {
            assert_eq!(n, 100_000);
            std::fs::read(&dest).unwrap()
        });
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), usize::from(r.is_ok()), "nothing unfinished stays");
        if let Ok(got) = &r {
            assert_eq!(got, &data);
        }
        let asked = body.lock().unwrap().clone();
        (r, asked)
    }

    fn whole(_: &str, data: &[u8]) -> Vec<u8> {
        [b"HTTP/1.1 200 OK\r\nContent-Length: 100000\r\nConnection: close\r\n\r\n", data].concat()
    }

    #[test]
    fn a_broken_download_goes_on_where_it_stopped() {
        let (r, asked) = broken_download("ETag: \"v1\"\r\n", |range, data| {
            let from: usize = range.trim_start_matches("bytes=").trim_end_matches('-').parse().unwrap();
            let head = format!("HTTP/1.1 206 Partial\r\nContent-Length: {}\r\nContent-Range: bytes {from}-99999/100000\r\nETag: \"v1\"\r\nConnection: close\r\n\r\n", 100_000 - from);
            [head.as_bytes(), &data[from..]].concat()
        });
        r.unwrap();
        assert!(asked.len() == 2 && asked[1].starts_with("bytes=") && asked[1] != "bytes=0-", "{asked:?}");
    }

    #[test]
    fn a_download_starts_over_when_the_rest_is_not_certain() {
        // The server sends the whole file again, or gave nothing to know the file by.
        for etag in ["ETag: \"v1\"\r\n", "ETag: W/\"v1\"\r\n", ""] {
            let (r, asked) = broken_download(etag, whole);
            r.unwrap();
            assert_eq!(asked.len(), 2, "{asked:?}");
            assert_eq!(asked[1].is_empty(), !etag.starts_with("ETag: \""), "{asked:?}");
        }
        // A part of another version of the file is never added to the first.
        let (r, asked) = broken_download("ETag: \"v1\"\r\n", |range, data| {
            if range.is_empty() {
                return whole(range, data);
            }
            let from: usize = range.trim_start_matches("bytes=").trim_end_matches('-').parse().unwrap();
            let head = format!("HTTP/1.1 206 Partial\r\nContent-Length: {}\r\nContent-Range: bytes {from}-99999/100000\r\nETag: \"v2\"\r\nConnection: close\r\n\r\n", 100_000 - from);
            [head.as_bytes(), &vec![0; 100_000 - from]].concat()
        });
        r.unwrap();
        assert_eq!(asked.len(), 3, "{asked:?}");
    }

    #[test]
    fn a_download_that_stays_broken_leaves_nothing() {
        let (r, asked) = broken_download("", |_, _| b"HTTP/1.1 200 OK\r\nContent-Length: 100000\r\nConnection: close\r\n\r\nabc".to_vec());
        assert!(r.is_err());
        assert_eq!(asked.len(), 3);
        // The server's "no" is final.
        let (r, asked) = broken_download("", |_, _| b"HTTP/1.1 403 No\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec());
        assert!(r.is_err());
        assert_eq!(asked.len(), 2);
    }

    #[test]
    fn content_ranges() {
        assert_eq!(content_range("bytes 5-9/10"), Some((5, 10)));
        for bad in ["bytes 5-8/10", "bytes 5-9/*", "bytes */10", "5-9/10", "bytes 5-18446744073709551615/0", ""] {
            assert_eq!(content_range(bad), None, "{bad}");
        }
    }

    #[test]
    fn loopback_hosts() {
        for h in ["localhost", "LOCALHOST.", "app.localhost", "127.0.0.1", "127.8.8.8", "::1", "[::1]"] {
            assert!(is_loopback_host(h), "{h}");
        }
        for h in ["paste.rs", "192.168.1.2", "10.0.0.1", "localhost.example.com", "", "::2"] {
            assert!(!is_loopback_host(h), "{h}");
        }
    }

    #[test]
    fn tls_offers_post_quantum_first() {
        let groups: Vec<_> = tls_provider().kx_groups.iter().map(|g| g.name()).collect();
        assert_eq!(groups.first(), Some(&rustls::NamedGroup::X25519MLKEM768), "{groups:?}");
        assert!(groups.contains(&rustls::NamedGroup::X25519), "classic fallback kept: {groups:?}");
    }

    #[test]
    fn url_validation() {
        // The rules without the test-copy guard (tests run as one: see .cargo/config.toml).
        assert!(check_url("https://example.com/x", false).is_ok());
        assert!(check_url("http://example.com/x", false).is_err());
        // Local hosts need no opt-in; look-alikes do.
        for ok in ["http://127.0.0.1:11434/v1", "http://localhost:8080", "http://192.168.1.20/dav", "http://10.0.0.2", "http://[::1]:80", "http://[fd00::1]/"] {
            assert!(check_url(ok, false).is_ok(), "{ok}");
        }
        for bad in ["http://localhost.evil.example", "http://8.8.8.8", "http://193.168.1.1", "http://example.localhost.com"] {
            assert!(check_url(bad, false).is_err(), "{bad}");
        }
        assert!(check_url("http://127.0.0.1:8080/x", true).is_ok());
        assert!(check_url("file:///etc/passwd", true).is_err());
        assert!(check_url("ftp://example.com", true).is_err());
        assert!(check_url("javascript:alert(1)", true).is_err());
        assert!(check_url("https://user:pw@example.com", false).is_err());
        assert!(check_url("not a url", false).is_err());
    }

    #[test]
    fn redaction() {
        assert_eq!(redact_url("https://a.com/p?key=SECRET"), "https://a.com/p?…");
        assert!(!sanitize_error("failed https://x.io/a?k=SECRET boom").contains("SECRET"));
        assert!(is_sensitive_header("Authorization"));
        assert!(is_sensitive_header("X-API-Key"));
        assert!(!is_sensitive_header("Content-Type"));
    }

    #[test]
    fn keys_in_paths_are_hidden() {
        for (url, shown) in [
            ("https://discord.com/api/webhooks/1234/S3cret", "https://discord.com/api/webhooks/[hidden]/[hidden]"),
            ("https://hooks.slack.com/services/T0/B0/Xy", "https://hooks.slack.com/services/[hidden]/[hidden]/[hidden]"),
            ("https://api.telegram.org/bot123:AAE-x/sendPhoto", "https://api.telegram.org/[hidden]/sendPhoto"),
            ("https://x.office.com/webhookb2/a@b/c", "https://x.office.com/webhookb2/[hidden]/[hidden]"),
            ("https://s.example/seafhttp/upload-api/2f1c0e9a-12ab-4c3d-9e8f-0a1b2c3d4e5f", "https://s.example/seafhttp/upload-api/[hidden]"),
            ("https://h.example/u/aB3dE5gH7jK9mN1p?sig=x", "https://h.example/u/[hidden]?…"),
            ("example.com/hook/abc?x=1", "example.com/hook/[hidden]?…"),
        ] {
            assert_eq!(redact_url(url), shown);
        }
        for url in [
            "https://api.backblazeb2.com/b2api/v3/b2_authorize_account",
            "https://api.dropboxapi.com/2/sharing/create_shared_link_with_settings",
            "https://graph.microsoft.com/v1.0/me/drive/root:/Captures/a.png:/createUploadSession",
            "https://dav.example/My%20Captures%202026/Captures-2026-12-07/Captare_2026-12-07_10-20-30.png",
            "https://www.flickr.com/services/oauth/access_token",
        ] {
            assert_eq!(redact_url(url), url);
        }
    }

    #[test]
    fn log_texts_name_the_problem_and_no_values() {
        let io = |k| ureq::Error::Io(io::Error::from(k));
        assert_eq!(http_problem(&io(io::ErrorKind::ConnectionRefused)), "connection refused");
        assert_eq!(http_problem(&ureq::Error::HostNotFound), "name not found (DNS)");
        let cert = rustls::Error::InvalidCertificate(rustls::CertificateError::Expired);
        let e = ureq::Error::Io(io::Error::new(io::ErrorKind::InvalidData, cert));
        assert!(describe_error(&e).starts_with("certificate problem: "), "{}", describe_error(&e));
        assert_eq!(json_shape(r#"{"a":{"link":"L"},"b":[1,2],"c d":1}"#).unwrap(), "{a{link}, b[2], …}");
        assert_eq!(json_shape("https://x"), None);
        let h = useful_headers([("WWW-Authenticate", "Digest nonce=N"), ("Set-Cookie", "c"), ("Retry-After", "5")].into_iter());
        assert_eq!(h, ", www-authenticate: Digest, retry-after: 5");
    }

    #[test]
    fn lost_upload_answers_stop_retries_and_fallbacks() {
        let http = Http::with_timeout(&crate::mock::insecure_settings(), Duration::from_secs(2)).unwrap();
        let cancel = AtomicBool::new(false);
        let mon = Monitor { progress: &|_, _| {}, cancel: &cancel };

        // The server reads the complete body and hangs up without an answer.
        let lost = raw_server(|mut s| {
            let mut body = [0; 5];
            s.read_exact(&mut body).unwrap();
        });
        let e = http.send(Request::post(lost).body(Body::Bytes(b"hello".to_vec())), &mon).unwrap_err();
        assert!(crate::is_unusable_answer(&e) && crate::stops_fallbacks(&e) && !crate::is_retryable(&e), "{e:#}");

        // The answer starts, but its body is cut off after the upload was accepted.
        let truncated = raw_server(|mut s| {
            use std::io::Write;
            let mut body = [0; 5];
            s.read_exact(&mut body).unwrap();
            s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\nConnection: close\r\n\r\nshort").unwrap();
        });
        let e = http.send(Request::post(truncated).body(Body::Bytes(b"hello".to_vec())), &mon).unwrap_err();
        assert!(crate::is_unusable_answer(&e) && crate::stops_fallbacks(&e) && !crate::is_retryable(&e), "{e:#}");
    }

    #[test]
    fn json_error_mentions_status() {
        let r = Response { status: 503, headers: vec![], body: "<html>Service Unavailable</html>".into(), binary: None, url: String::new(), sent_body: false };
        let err = r.json().unwrap_err();
        let e = format!("{err:#}");
        assert!(e.contains("HTTP 503") && e.contains("Service Unavailable"), "{e}");
        assert!(crate::is_retryable(&err));
        // A 4xx page that is not JSON is the server's final answer: not tried again.
        let r = Response { status: 403, headers: vec![], body: "<html>Forbidden</html>".into(), binary: None, url: String::new(), sent_body: false };
        let err = r.json().unwrap_err();
        assert_eq!(err.downcast_ref::<crate::HttpStatus>().map(|s| s.status), Some(403));
        assert!(!crate::is_retryable(&err));
        // A 2xx answer to a GET that is not JSON stays a plain error.
        let r = Response { status: 200, headers: vec![], body: "<html>ok</html>".into(), binary: None, url: String::new(), sent_body: false };
        let err = r.json().unwrap_err();
        assert!(err.downcast_ref::<crate::HttpStatus>().is_none() && !crate::is_unusable_answer(&err));
        assert!(format!("{err:#}").contains("<html>ok</html>"), "{err:#}");
        // After an upload the file may be stored: not tried again, no fallback.
        let r = Response { sent_body: true, ..r };
        let err = r.json().unwrap_err();
        assert!(crate::is_unusable_answer(&err) && crate::stops_fallbacks(&err) && !crate::is_retryable(&err), "{err:#}");
        assert!(format!("{err:#}").contains("<html>ok</html>"), "{err:#}");
    }

    #[test]
    fn header_values_are_ascii() {
        let v = |s: &str| header_value("X", s).map(|h| h.to_str().unwrap().to_string());
        assert_eq!(v(" plain.png ").unwrap(), "plain.png");
        assert_eq!(v("été 🌞.png").unwrap(), "%C3%A9t%C3%A9 %F0%9F%8C%9E.png");
        // JSON stays JSON: the same string, escaped.
        let j = v(r#"{"path":"/é🌞"}"#).unwrap();
        assert_eq!(j, r#"{"path":"/\u00e9\ud83c\udf1e"}"#);
        assert_eq!(serde_json::from_str::<serde_json::Value>(&j).unwrap()["path"], "/é🌞");
        // A line break would end the header: refused, not tried again.
        let e = v("a\r\nX-Evil: 1").unwrap_err();
        assert!(crate::is_refused(&e) && !crate::is_retryable(&e));
        assert!(v("tab\there").is_ok());
        assert_eq!(v("{\"a\":\"\u{92}\"}").unwrap(), r#"{"a":"\u0092"}"#);
        // A bracket alone doesn't make it JSON.
        assert_eq!(v("[1] é.png").unwrap(), "[1] %C3%A9.png");
        assert!(v("[1] a\u{92}").is_err());
    }

    #[test]
    fn pct_encoding() {
        assert_eq!(pct("a b&c/d~"), "a%20b%26c%2Fd~");
        assert_eq!(pct("é"), "%C3%A9");
    }

    #[test]
    fn public_and_local_host_rules() {
        // Plain HTTP is only allowed automatically on loopback, RFC1918 private, link-local, or localhost.
        assert!(is_local_host(&Url::parse("http://127.0.0.1:8080").unwrap()));
        assert!(is_local_host(&Url::parse("http://10.0.0.5").unwrap()));
        assert!(is_local_host(&Url::parse("http://192.168.1.1").unwrap()));
        assert!(is_local_host(&Url::parse("http://[::ffff:127.0.0.1]").unwrap()));
        assert!(!is_local_host(&Url::parse("http://100.64.0.1").unwrap()), "CGNAT must not allow unencrypted HTTP");
        assert!(!is_local_host(&Url::parse("http://224.0.0.1").unwrap()));
        assert!(!is_local_host(&Url::parse("http://255.255.255.255").unwrap()));

        // check_public blocks CGNAT, multicast, broadcast, unspecified, reserved, benchmark, NAT64, IPv4-mapped IPv6, and allows public IPv6 literals.
        for bad in [
            "http://127.0.0.1/a",
            "http://100.64.0.1/a",
            "http://0.0.0.0/a",
            "http://0.1.2.3/a",
            "http://198.18.0.1/a",
            "http://240.0.0.1/a",
            "http://224.0.0.1/a",
            "http://[::ffff:10.0.0.1]/a",
            "http://[fe80::1]/a",
            "https://[64:ff9b::127.0.0.1]/a",
        ] {
            assert!(check_public(&Url::parse(bad).unwrap(), false).is_err(), "{bad} should be blocked");
        }
        assert!(check_public(&Url::parse("https://[2606:4700:4700::1111]/a").unwrap(), false).is_ok());
        // DNS64/NAT64 wrapping a public IPv4 address must stay allowed, while private targets stay blocked.
        assert!(check_public(&Url::parse("https://[64:ff9b::808:808]/a").unwrap(), false).is_ok());
        assert!(check_public(&Url::parse("https://[64:ff9b::10.0.0.1]/a").unwrap(), false).is_err());
        // Benchmark 198.18.0.0/15 is refused as a literal, allowed for DNS results (fake-IP TUN proxies).
        assert!(!is_non_public_ip("198.18.0.1".parse().unwrap(), false));
        assert!(is_non_public_ip("198.18.0.1".parse().unwrap(), true));
    }
}
