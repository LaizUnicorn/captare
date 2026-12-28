//! Azure Blob Storage.

use super::*;

pub(super) struct Azure {
    account: String,
    container: String,
    host: String,
}

impl Azure {
    pub(super) fn from_ctx(ctx: &UploadContext) -> Result<Azure> {
        let account = ctx.opt("account");
        let container = ctx.opt("container");
        if account.is_empty() || !account.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit()) {
            bail!("invalid Azure storage account name");
        }
        if container.is_empty() || !container.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-') {
            bail!("invalid Azure container name");
        }
        let host = ctx.api(&format!("https://{account}.blob.core.windows.net"));
        Ok(Azure { account, container, host })
    }

    /// Signed (Shared Key) or SAS request. `blob` is the decoded blob name (`""` = container).
    pub(super) fn request(&self, ctx: &UploadContext, method: Method, blob: &str, query: &[(&str, &str)]) -> Result<Request> {
        let resource = if blob.is_empty() { format!("/{}", self.container) } else { format!("/{}/{}", self.container, encode_path(blob)) };
        let qs: Vec<String> = query.iter().map(|(k, v)| format!("{k}={}", pct(v))).collect();
        let date = Utc::now().format("%a, %d %b %Y %H:%M:%S GMT").to_string();
        let mut url = format!("{}{resource}", self.host);
        if !qs.is_empty() {
            url = format!("{url}?{}", qs.join("&"));
        }
        if let Some(sas) = ctx.secret("azure", "sas") {
            let sep = if qs.is_empty() { '?' } else { '&' };
            url = format!("{url}{sep}{}", sas.trim_start_matches('?'));
            return Ok(Request::new(method, url).header("x-ms-date", date).header("x-ms-version", "2021-08-06"));
        }
        let key = need(ctx.secret("azure", "access_key"), "Azure account key")?;
        let ms = [("x-ms-date", date.as_str()), ("x-ms-version", "2021-08-06")];
        let canon_headers: String = ms.iter().map(|(k, v)| format!("{k}:{v}\n")).collect();
        let mut q: Vec<(String, &str)> = query.iter().map(|(k, v)| (k.to_ascii_lowercase(), *v)).collect();
        q.sort();
        let canon_query: String = q.iter().map(|(k, v)| format!("\n{k}:{v}")).collect();
        let sts = format!("{}{}{canon_headers}/{}{resource}{canon_query}", method.as_str(), "\n".repeat(12), self.account);
        let key = base64::engine::general_purpose::STANDARD.decode(key.trim()).context("Azure account key is not valid base64")?;
        use hmac::Mac;
        let mut mac = hmac::Hmac::<sha2::Sha256>::new_from_slice(&key).map_err(|_| anyhow!("invalid key"))?;
        mac.update(sts.as_bytes());
        let sig = base64::engine::general_purpose::STANDARD.encode(mac.finalize().into_bytes());
        let mut req = Request::new(method, url).header("Authorization", format!("SharedKey {}:{sig}", self.account));
        for (k, v) in ms {
            req = req.header(k, v);
        }
        Ok(req)
    }

    pub(super) fn public_url(&self, ctx: &UploadContext, blob: &str) -> String {
        let enc = encode_path(blob);
        let custom = ctx.opt("public_url");
        if custom.trim().is_empty() {
            format!("https://{}.blob.core.windows.net/{}/{enc}", self.account, self.container)
        } else {
            format!("{}/{enc}", base(&custom))
        }
    }

    pub(super) fn fail(what: &str, r: &crate::http::Response) -> anyhow::Error {
        let msg = crate::syntax::xml_path(&r.body, "//Message").unwrap_or_else(|_| snippet(&r.body));
        anyhow!("Azure {what} failed (HTTP {}): {msg}", r.status)
    }

    /// The entries of `dir` whose names begin with `start`.
    pub(super) fn list(&self, ctx: &UploadContext, dir: &str, start: &str) -> Result<Vec<RemoteEntry>> {
        let prefix = if dir.is_empty() { start.to_string() } else { format!("{dir}/{start}") };
        let mut out = Vec::new();
        let mut marker: Option<String> = None;
        for n in 1..=100 {
            ctx.check_cancel()?;
            let mut q = vec![("comp", "list"), ("delimiter", "/"), ("prefix", prefix.as_str()), ("restype", "container")];
            if let Some(m) = marker.as_deref() {
                q.push(("marker", m));
            }
            let r = ctx.send(self.request(ctx, Method::GET, "", &q)?)?;
            if !r.is_success() {
                return Err(Self::fail("listing", &r));
            }
            let doc = Xml::parse(&r.body)?;
            let root = doc.root();
            if let Some(blobs) = root.child("Blobs") {
                for p in blobs.all("BlobPrefix") {
                    let Some(name) = p.text_of("Name") else { continue };
                    let path = name.trim_end_matches('/').to_string();
                    if !path.is_empty() && path != dir {
                        out.push(RemoteEntry { name: file_name_of(&path), path, is_dir: true, size: None, modified: None, public_url: None });
                    }
                }
                for b in blobs.all("Blob") {
                    let Some(name) = b.text_of("Name") else { continue };
                    let props = b.child("Properties");
                    out.push(RemoteEntry {
                        name: file_name_of(name),
                        path: name.to_string(),
                        is_dir: false,
                        size: props.and_then(|p| p.text_of("Content-Length")).and_then(|s| s.parse().ok()),
                        modified: props.and_then(|p| p.text_of("Last-Modified")).and_then(parse_rfc2822),
                        public_url: Some(self.public_url(ctx, name)),
                    });
                }
            }
            marker = root.text_of("NextMarker").filter(|m| !m.is_empty()).map(str::to_string);
            if marker.is_none() {
                break;
            }
            next_page("azure", n, out.len());
        }
        Ok(out)
    }

    pub(super) fn delete(&self, ctx: &UploadContext, blob: &str) -> Result<()> {
        let r = ctx.send(self.request(ctx, Method::DELETE, blob, &[])?)?;
        if !r.is_success() {
            return Err(Self::fail("delete", &r));
        }
        Ok(())
    }

    pub(super) fn download(&self, ctx: &UploadContext, blob: &str, dest: &Path) -> Result<()> {
        http_download(ctx, self.request(ctx, Method::GET, blob, &[])?, dest).context("Azure download")
    }
}
