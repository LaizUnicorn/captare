//! Hardened HTTP layer on top of `ureq`.
//!
//! * Only `https://` (or `http://` when explicitly allowed) URLs are accepted.
//! * Redirects are followed manually (max [`MAX_REDIRECTS`]) so every hop is validated;
//!   credentials are dropped when a redirect changes origin.
//! * Response bodies are capped at [`MAX_RESPONSE`] bytes.
//! * Upload progress is reported and uploads can be cancelled.
//! * Error messages never contain header values or URL query strings (which may hold
//!   API keys).

use std::io::{self, Read};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use ureq::http;
use url::Url;

use crate::multipart::Multipart;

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

/// Headers whose values must never appear in logs or errors.
const SENSITIVE_HEADERS: &[&str] = &[
    "authorization",
    "proxy-authorization",
    "cookie",
    "x-api-key",
    "api-key",
    "x-auth-token",
    "token",
];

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
/// it needs no "Allow insecure HTTP" (local AI servers, LAN self-hosting).
pub fn is_local_host(url: &Url) -> bool {
    match url.host() {
        Some(url::Host::Ipv4(a)) => a.is_loopback() || a.is_private() || a.is_link_local(),
        Some(url::Host::Ipv6(a)) => {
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

/// Whether `host` (name or address, IPv6 with or without brackets) is this machine.
pub fn is_loopback_host(host: &str) -> bool {
    let h = host.trim().trim_start_matches('[').trim_end_matches(']').trim_end_matches('.').to_ascii_lowercase();
    h == "localhost" || h.ends_with(".localhost") || h.parse::<std::net::IpAddr>().is_ok_and(|a| a.is_loopback())
}

/// Test copies (debug build + `CAPTARE_TEST_HOME`) connect only to this machine; anything
/// else is refused unless `CAPTARE_TEST_ALLOW_NET=1` says the test means it.
pub fn guard_test_host(host: &str) -> Result<()> {
    if captare_core::paths::is_test_copy() && !is_loopback_host(host) && std::env::var("CAPTARE_TEST_ALLOW_NET").as_deref() != Ok("1") {
        bail!("test copy: refusing to connect to {host} (only this machine; set CAPTARE_TEST_ALLOW_NET=1 to allow)");
    }
    Ok(())
}

/// Validate and parse a URL for outgoing requests.
pub fn validate_url(raw: &str, allow_insecure: bool) -> Result<Url> {
    let url = Url::parse(raw.trim()).map_err(|e| anyhow!("invalid URL {}: {e}", redact_url(raw)))?;
    match url.scheme() {
        "https" => {}
        "http" if allow_insecure || is_local_host(&url) => {}
        "http" => bail!(
            "refusing insecure http:// URL {} (enable \"Allow insecure HTTP\" to permit it)",
            redact_url(raw)
        ),
        s => bail!("unsupported URL scheme {s:?}"),
    }
    if url.host_str().is_none_or(str::is_empty) {
        bail!("URL has no host");
    }
    guard_test_host(url.host_str().unwrap_or_default())?;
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

/// Strip query, fragment and userinfo from a URL for display.
pub fn redact_url(raw: &str) -> String {
    match Url::parse(raw) {
        Ok(mut u) => {
            let had_query = u.query().is_some();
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
            let mut s: String = raw[..cut].chars().take(200).collect();
            if cut < raw.len() {
                s.push_str("?…");
            }
            s
        }
    }
}

/// Request body. Re-creatable so 307/308 redirects can replay it.
pub enum Body {
    Empty,
    Bytes(Vec<u8>),
    /// Raw file contents streamed from disk.
    File(PathBuf),
    Multipart(Multipart),
}

pub struct Request {
    pub method: http::Method,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Body,
}

impl Request {
    pub fn new(method: http::Method, url: impl Into<String>) -> Request {
        Request { method, url: url.into(), headers: Vec::new(), body: Body::Empty }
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
    fn has_header(&self, name: &str) -> bool {
        self.headers.iter().any(|(k, _)| k.eq_ignore_ascii_case(name))
    }
}

#[derive(Debug, Clone)]
pub struct Response {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: String,
    /// Final URL after redirects.
    pub url: String,
}

impl Response {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }
    pub fn is_success(&self) -> bool {
        (200..300).contains(&self.status)
    }
    pub fn json(&self) -> Result<serde_json::Value> {
        serde_json::from_str(&self.body).with_context(|| {
            if self.is_success() {
                format!("invalid JSON response: {}", snippet(&self.body))
            } else {
                format!("server returned HTTP {}: {}", self.status, snippet(&self.body))
            }
        })
    }
    /// Error unless 2xx, with a short body snippet for diagnostics.
    pub fn error_for_status(self) -> Result<Response> {
        if self.is_success() {
            Ok(self)
        } else {
            Err(anyhow!("server returned HTTP {}: {}", self.status, snippet(&self.body)))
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

pub struct Http {
    agent: ureq::Agent,
    timeout: Duration,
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
        Ok(Http { agent: b.build().into(), timeout, allow_insecure: settings.allow_insecure_http })
    }

    pub fn send(&self, req: Request, mon: &Monitor) -> Result<Response> {
        self.send_with(req, mon, false, |resp, url| {
            let mut resp = resp;
            let status = resp.status().as_u16();
            let headers = header_list(&resp);
            let bytes = resp
                .body_mut()
                .with_config()
                .limit(MAX_RESPONSE)
                .read_to_vec()
                .map_err(|e| anyhow!("reading response failed: {}", sanitize_error(&e.to_string())))?;
            Ok(Response { status, headers, body: String::from_utf8_lossy(&bytes).into_owned(), url: url.to_string() })
        })
    }

    /// Send `req` (following validated redirects) and stream a successful body into
    /// `dest`, failing when it exceeds `max` bytes. Progress is reported while reading.
    /// The file is written to a temporary sibling first and only renamed on success.
    pub fn download(&self, req: Request, mon: &Monitor, dest: &std::path::Path, max: u64) -> Result<u64> {
        self.send_with(req, mon, true, |mut resp, _url| {
            let status = resp.status().as_u16();
            if !(200..300).contains(&status) {
                let body = resp.body_mut().with_config().limit(64 * 1024).read_to_vec().unwrap_or_default();
                bail!("server returned HTTP {status}: {}", snippet(&String::from_utf8_lossy(&body)));
            }
            let total = resp
                .headers()
                .get("content-length")
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.trim().parse::<u64>().ok())
                .unwrap_or(0);
            if total > max {
                return Err(no_room(total, max));
            }
            let reader = resp.into_body().into_reader();
            copy_capped(reader, dest, max, total, mon.progress, mon.cancel)
        })
    }

    fn send_with<R>(
        &self,
        mut req: Request,
        mon: &Monitor,
        download: bool,
        mut finish: impl FnMut(http::Response<ureq::Body>, &Url) -> Result<R>,
    ) -> Result<R> {
        let mut url = validate_url(&req.url, self.allow_insecure)?;
        let origin = url.origin();
        for _hop in 0..=MAX_REDIRECTS {
            if mon.cancel.load(Ordering::Relaxed) {
                bail!("upload cancelled");
            }
            let resp = self.send_once(&req, &url, mon, download)?;
            let status = resp.status().as_u16();
            if matches!(status, 301 | 302 | 303 | 307 | 308) {
                let loc = resp
                    .headers()
                    .get("location")
                    .and_then(|v| v.to_str().ok())
                    .ok_or_else(|| anyhow!("redirect without Location"))?
                    .to_string();
                let next = check_redirect(&url, &loc, self.allow_insecure)?;
                if next.origin() != origin {
                    // Never leak credentials to another origin: custom auth headers
                    // (`.sxcu` can name them anything) are dropped by allowlist, and a
                    // request body (which may carry API keys in form fields, and the
                    // user's file) is never replayed to a different host.
                    if matches!(status, 307 | 308) && !matches!(req.body, Body::Empty) {
                        bail!("refusing to resend the request body to another host ({})", redact_url(next.as_str()));
                    }
                    req.headers.retain(|(k, _)| is_cross_origin_safe_header(k));
                }
                if matches!(status, 301..=303) && req.method != http::Method::HEAD {
                    req.method = http::Method::GET;
                    req.body = Body::Empty;
                    req.headers.retain(|(k, _)| !k.eq_ignore_ascii_case("content-type") && !k.eq_ignore_ascii_case("content-length"));
                }
                url = next;
                continue;
            }
            return finish(resp, &url);
        }
        bail!("too many redirects")
    }

    fn send_once(&self, req: &Request, url: &Url, mon: &Monitor, download: bool) -> Result<http::Response<ureq::Body>> {
        let mut b = http::Request::builder().method(req.method.clone()).uri(url.as_str());
        for (k, v) in &req.headers {
            let name = http::HeaderName::from_bytes(k.trim().as_bytes()).map_err(|_| anyhow!("invalid header name {k:?}"))?;
            let value = http::HeaderValue::from_str(v.trim()).map_err(|_| anyhow!("invalid value for header {k:?}"))?;
            b = b.header(name, value);
        }
        let (reader, len): (Option<Box<dyn Read + Send>>, u64) = match &req.body {
            Body::Empty => (None, 0),
            Body::Bytes(v) => (Some(Box::new(io::Cursor::new(v.clone()))), v.len() as u64),
            Body::File(p) => {
                let f = std::fs::File::open(p).with_context(|| format!("cannot open {}", p.display()))?;
                let len = f.metadata()?.len();
                (Some(Box::new(f.take(len))), len)
            }
            Body::Multipart(m) => {
                let len = m.content_length()?;
                (Some(m.reader()?), len)
            }
        };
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
                self.agent.run(self.agent.configure_request(r).timeout_global(total).timeout_recv_body(answer).build())
            }
        };
        result.map_err(|e| {
            if mon.cancel.load(Ordering::Relaxed) {
                anyhow!("upload cancelled")
            } else {
                anyhow!("request to {} failed: {}", redact_url(url.as_str()), sanitize_error(&e.to_string()))
            }
        })
    }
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
    anyhow!("not enough free disk space: the file has {} MB, there is room for {} MB", mb(size), max >> 20)
}

/// Stream `reader` into `dest` (via a `.part` sibling renamed on success), at most `max`
/// bytes, reporting progress against `total` (0 = unknown) and honouring `cancel`.
pub fn copy_capped(
    mut reader: impl Read,
    dest: &std::path::Path,
    max: u64,
    total: u64,
    progress: &(dyn Fn(u64, u64) + Sync),
    cancel: &AtomicBool,
) -> Result<u64> {
    use std::io::Write;
    let name = dest.file_name().ok_or_else(|| anyhow!("invalid destination path"))?.to_string_lossy().into_owned();
    let tmp = dest.with_file_name(format!(".{name}.part"));
    let res = (|| -> Result<u64> {
        let mut f = captare_core::fsutil::create_private_file(&tmp).with_context(|| format!("cannot create {}", tmp.display()))?;
        let mut buf = vec![0u8; 64 * 1024];
        let mut done = 0u64;
        loop {
            if cancel.load(Ordering::Relaxed) {
                bail!("download cancelled");
            }
            let n = match reader.read(&mut buf) {
                Ok(n) => n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(anyhow!("download failed: {}", sanitize_error(&e.to_string()))),
            };
            if n == 0 {
                break;
            }
            done += n as u64;
            if done > max {
                return Err(no_room(total.max(done), max));
            }
            f.write_all(&buf[..n])?;
            progress(done, total.max(done));
        }
        f.flush()?;
        f.sync_all().ok();
        Ok(done)
    })();
    match res {
        Ok(n) => {
            std::fs::rename(&tmp, dest).with_context(|| format!("cannot write {}", dest.display()))?;
            Ok(n)
        }
        Err(e) => {
            let _ = std::fs::remove_file(&tmp);
            Err(e)
        }
    }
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

    /// Network: a real handshake with a server that supports it settles on the hybrid
    /// post-quantum group. `cargo test -p captare-upload -- --ignored post_quantum`
    #[test]
    #[ignore]
    fn post_quantum_handshake() {
        use std::io::Write as _;
        let mut roots = rustls::RootCertStore::empty();
        roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
        let cfg = rustls::ClientConfig::builder_with_provider(tls_provider()).with_safe_default_protocol_versions().unwrap().with_root_certificates(roots).with_no_client_auth();
        for host in ["cloudflare.com", "www.google.com"] {
            let mut conn = rustls::ClientConnection::new(std::sync::Arc::new(cfg.clone()), host.to_string().try_into().unwrap()).unwrap();
            let mut tcp = std::net::TcpStream::connect((host, 443)).unwrap();
            let mut tls = rustls::Stream::new(&mut conn, &mut tcp);
            tls.write_all(format!("HEAD / HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n").as_bytes()).unwrap();
            let group = conn.negotiated_key_exchange_group().map(|g| g.name());
            eprintln!("{host}: {group:?}");
            assert_eq!(group, Some(rustls::NamedGroup::X25519MLKEM768), "{host}");
        }
    }

    #[test]
    fn url_validation() {
        assert!(validate_url("https://example.com/x", false).is_ok());
        assert!(validate_url("http://example.com/x", false).is_err());
        // Local hosts need no opt-in; look-alikes do.
        for ok in ["http://127.0.0.1:11434/v1", "http://localhost:8080", "http://192.168.1.20/dav", "http://10.0.0.2", "http://[::1]:80", "http://[fd00::1]/"] {
            assert!(validate_url(ok, false).is_ok(), "{ok}");
        }
        for bad in ["http://localhost.evil.example", "http://8.8.8.8", "http://193.168.1.1", "http://example.localhost.com"] {
            assert!(validate_url(bad, false).is_err(), "{bad}");
        }
        assert!(validate_url("http://127.0.0.1:8080/x", true).is_ok());
        assert!(validate_url("file:///etc/passwd", true).is_err());
        assert!(validate_url("ftp://example.com", true).is_err());
        assert!(validate_url("javascript:alert(1)", true).is_err());
        assert!(validate_url("https://user:pw@example.com", false).is_err());
        assert!(validate_url("not a url", false).is_err());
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
    fn json_error_mentions_status() {
        let r = Response { status: 503, headers: vec![], body: "<html>Service Unavailable</html>".into(), url: String::new() };
        let e = format!("{:#}", r.json().unwrap_err());
        assert!(e.contains("HTTP 503") && e.contains("Service Unavailable"), "{e}");
    }

    #[test]
    fn pct_encoding() {
        assert_eq!(pct("a b&c/d~"), "a%20b%26c%2Fd~");
        assert_eq!(pct("é"), "%C3%A9");
    }
}
