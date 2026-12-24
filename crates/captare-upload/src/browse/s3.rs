//! Amazon S3 and S3-compatible storage.

use super::*;

pub(super) struct S3 {
    scheme: String,
    host: String,
    bucket: String,
    region: String,
    path_style: bool,
    access: String,
    secret: String,
}

impl S3 {
    pub(super) fn from_ctx(ctx: &UploadContext) -> Result<S3> {
        let access = need(ctx.secret("s3", "access_key"), "S3 access key")?.to_string();
        let secret = need(ctx.secret("s3", "secret_key"), "S3 secret key")?.to_string();
        let bucket = ctx.opt("bucket");
        if bucket.is_empty()
            || bucket.contains("..")
            || bucket.starts_with('.')
            || bucket.ends_with('.')
            || !bucket.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | '_'))
        {
            bail!("invalid S3 bucket name");
        }
        let endpoint = ctx.opt_or("endpoint", "s3.amazonaws.com");
        let (scheme, host) = match endpoint.trim().split_once("://") {
            Some((s, h)) => (s.to_string(), h.trim_end_matches('/').to_string()),
            None => ("https".to_string(), endpoint.trim().trim_end_matches('/').to_string()),
        };
        if host.contains('/') || host.is_empty() {
            bail!("S3 endpoint must be a host name, e.g. s3.amazonaws.com");
        }
        let path_style = ctx.opt_bool("path_style", false) || bucket.contains('.');
        Ok(S3 { scheme, host, region: ctx.opt_or("region", "us-east-1"), bucket, path_style, access, secret })
    }

    pub(super) fn creds(&self) -> Credentials<'_> {
        Credentials { access_key: &self.access, secret_key: &self.secret, region: &self.region, service: "s3" }
    }

    /// (`scheme://host`, canonical URI) for an encoded key (`""` = bucket root).
    pub(super) fn target(&self, enc_key: &str) -> (String, String) {
        if self.path_style {
            let uri = if enc_key.is_empty() { format!("/{}", self.bucket) } else { format!("/{}/{enc_key}", self.bucket) };
            (format!("{}://{}", self.scheme, self.host), uri)
        } else {
            (format!("{}://{}.{}", self.scheme, self.bucket, self.host), format!("/{enc_key}"))
        }
    }

    pub(super) fn signed(&self, ctx: &UploadContext, method: &str, key: &str, query: &[(&str, &str)]) -> Result<Request> {
        let enc = crate::builtin::storage::encode_key(key);
        let (origin, uri) = self.target(&enc);
        let mut q: Vec<String> = query.iter().map(|(k, v)| format!("{}={}", sigv4::uri_encode(k, false), sigv4::uri_encode(v, false))).collect();
        q.sort();
        let url = if q.is_empty() { format!("{origin}{uri}") } else { format!("{origin}{uri}?{}", q.join("&")) };
        let parsed = crate::http::validate_url(&url, ctx.settings.allow_insecure_http)?;
        let host_header = match parsed.port() {
            Some(p) => format!("{}:{p}", parsed.host_str().unwrap_or_default()),
            None => parsed.host_str().unwrap_or_default().to_string(),
        };
        let now = Utc::now();
        let amz_date = now.format("%Y%m%dT%H%M%SZ").to_string();
        let hdrs = [("host", host_header.as_str()), ("x-amz-content-sha256", sigv4::EMPTY_SHA256), ("x-amz-date", amz_date.as_str())];
        let auth = sigv4::authorization(&self.creds(), method, &uri, query, &hdrs, sigv4::EMPTY_SHA256, now);
        Ok(Request::new(Method::from_bytes(method.as_bytes())?, url)
            .header("Authorization", auth)
            .header("x-amz-content-sha256", sigv4::EMPTY_SHA256)
            .header("x-amz-date", amz_date))
    }

    /// Same URL the uploader returns after an upload.
    pub(super) fn public_url(&self, ctx: &UploadContext, key: &str) -> Option<String> {
        let enc = crate::builtin::storage::encode_key(key);
        let (origin, uri) = self.target(&enc);
        let url = format!("{origin}{uri}");
        let public = ctx.opt("public_url");
        let expiry: u64 = ctx.opt("signed_url_expiry").trim().parse().unwrap_or(0);
        if expiry > 0 {
            let parsed = url::Url::parse(&url).ok()?;
            let host = parsed.host_str().unwrap_or_default().to_string() + &parsed.port().map(|p| format!(":{p}")).unwrap_or_default();
            let q = sigv4::presign_query(&self.creds(), "GET", &uri, &host, expiry.min(604_800), Utc::now());
            Some(format!("{url}?{q}"))
        } else if public.trim().is_empty() {
            Some(url)
        } else {
            Some(format!("{}/{enc}", base(&public)))
        }
    }

    pub(super) fn fail(what: &str, r: &crate::http::Response) -> anyhow::Error {
        let msg = crate::syntax::xml_path(&r.body, "//Message").unwrap_or_else(|_| snippet(&r.body));
        anyhow!("S3 {what} failed (HTTP {}): {msg}", r.status)
    }

    /// The entries of `dir` whose names begin with `start`.
    pub(super) fn list(&self, ctx: &UploadContext, dir: &str, start: &str) -> Result<Vec<RemoteEntry>> {
        let prefix = if dir.is_empty() { start.to_string() } else { format!("{dir}/{start}") };
        let mut out = Vec::new();
        let mut token: Option<String> = None;
        for n in 1..=100 {
            ctx.check_cancel()?;
            let mut q = vec![("delimiter", "/"), ("list-type", "2"), ("prefix", prefix.as_str())];
            if let Some(t) = token.as_deref() {
                q.push(("continuation-token", t));
            }
            let r = ctx.send(self.signed(ctx, "GET", "", &q)?)?;
            if !r.is_success() {
                return Err(Self::fail("listing", &r));
            }
            let doc = Xml::parse(&r.body)?;
            let root = doc.root();
            for p in root.all("CommonPrefixes") {
                let Some(full) = p.text_of("Prefix") else { continue };
                let path = full.trim_end_matches('/').to_string();
                if path.is_empty() || path == dir {
                    continue;
                }
                out.push(RemoteEntry { name: file_name_of(&path), path, is_dir: true, size: None, modified: None, public_url: None });
            }
            for c in root.all("Contents") {
                let Some(key) = c.text_of("Key") else { continue };
                if key.ends_with('/') {
                    continue; // folder marker
                }
                out.push(RemoteEntry {
                    name: file_name_of(key),
                    path: key.to_string(),
                    is_dir: false,
                    size: c.text_of("Size").and_then(|s| s.parse().ok()),
                    modified: c.text_of("LastModified").and_then(parse_rfc3339),
                    public_url: self.public_url(ctx, key),
                });
            }
            let truncated = root.text_of("IsTruncated").is_some_and(|t| t.eq_ignore_ascii_case("true"));
            token = root.text_of("NextContinuationToken").map(str::to_string);
            if !truncated || token.is_none() {
                if truncated {
                    log::warn!("s3: there are more entries, but no way to get them was sent");
                }
                break;
            }
            next_page("s3", n, out.len());
        }
        Ok(out)
    }

    pub(super) fn delete(&self, ctx: &UploadContext, key: &str) -> Result<()> {
        let r = ctx.send(self.signed(ctx, "DELETE", key, &[])?)?;
        if !r.is_success() {
            return Err(Self::fail("delete", &r));
        }
        Ok(())
    }

    pub(super) fn download(&self, ctx: &UploadContext, key: &str, dest: &Path) -> Result<()> {
        http_download(ctx, self.signed(ctx, "GET", key, &[])?, dest).context("S3 download")
    }
}
