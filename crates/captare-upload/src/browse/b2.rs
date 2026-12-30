//! Backblaze B2.

use super::*;

pub(super) struct B2 {
    token: String,
    api_url: String,
    download_url: String,
    bucket: String,
    bucket_id: String,
}

impl B2 {
    pub(super) fn authorize(ctx: &UploadContext) -> Result<B2> {
        let basic = format!(
            "Basic {}",
            base64::engine::general_purpose::STANDARD.encode(format!(
                "{}:{}",
                need(ctx.secret("b2", "key_id"), "key ID")?,
                need(ctx.secret("b2", "app_key"), "application key")?
            ))
        );
        let bucket = ctx.opt("bucket");
        let api = ctx.api("https://api.backblazeb2.com");
        let a = ctx.send(Request::get(format!("{api}/b2api/v2/b2_authorize_account")).header("Authorization", basic))?;
        if !a.is_success() {
            bail!("B2 authorization failed (HTTP {}): {}", a.status, snippet(&a.body));
        }
        let av = a.json()?;
        let token = json_str(&av, &["authorizationToken"]).ok_or_else(|| anyhow!("B2: no token"))?.to_string();
        captare_core::logs::hide_values([token.as_str()]);
        let api_url = json_str(&av, &["apiUrl"]).ok_or_else(|| anyhow!("B2: no apiUrl"))?.to_string();
        let download_url = json_str(&av, &["downloadUrl"]).unwrap_or_default().to_string();
        let account = json_str(&av, &["accountId"]).unwrap_or_default().to_string();
        let bucket_id = match crate::builtin::selfhosted::b2_key_bucket(&av, &bucket)? {
            Some(id) => id,
            None => {
                log::debug!("b2: the key is good for all buckets, looking up {bucket}");
                let l = ctx.send(
                    Request::post(format!("{api_url}/b2api/v2/b2_list_buckets"))
                        .header("Authorization", token.clone())
                        .json(&serde_json::json!({"accountId": account, "bucketName": bucket})),
                )?;
                l.json()?.pointer("/buckets/0/bucketId").and_then(|v| v.as_str()).ok_or_else(|| anyhow!("B2 bucket {bucket:?} not found"))?.to_string()
            }
        };
        Ok(B2 { token, api_url, download_url, bucket, bucket_id })
    }

    pub(super) fn call(&self, ctx: &UploadContext, op: &str, body: serde_json::Value) -> Result<serde_json::Value> {
        let r = ctx.send(Request::post(format!("{}/b2api/v2/{op}", self.api_url)).header("Authorization", self.token.clone()).json(&body))?;
        if !r.is_success() {
            bail!("B2 {op} failed (HTTP {}): {}", r.status, snippet(&r.body));
        }
        r.json()
    }

    pub(super) fn public_url(&self, ctx: &UploadContext, name: &str) -> String {
        let enc = crate::builtin::storage::encode_key(name);
        let custom = ctx.opt("public_url");
        if custom.trim().is_empty() { format!("{}/file/{}/{enc}", self.download_url, pct(&self.bucket)) } else { format!("{}/{enc}", base(&custom)) }
    }

    /// The entries of `dir` whose names begin with `start`.
    pub(super) fn list(&self, ctx: &UploadContext, dir: &str, start: &str) -> Result<Vec<RemoteEntry>> {
        let prefix = if dir.is_empty() { start.to_string() } else { format!("{dir}/{start}") };
        let mut out = Vec::new();
        let mut start: Option<String> = None;
        for n in 1..=100 {
            ctx.check_cancel()?;
            let mut body = serde_json::json!({"bucketId": self.bucket_id, "prefix": prefix, "delimiter": "/", "maxFileCount": 1000});
            if let Some(s) = &start {
                body["startFileName"] = serde_json::Value::String(s.clone());
            }
            let v = self.call(ctx, "b2_list_file_names", body)?;
            for f in v["files"].as_array().into_iter().flatten() {
                let Some(name) = f["fileName"].as_str() else { continue };
                let is_dir = f["action"].as_str() == Some("folder") || name.ends_with('/');
                let path = name.trim_end_matches('/').to_string();
                if path.is_empty() || path == dir || name.ends_with("/.bzEmpty") {
                    continue;
                }
                out.push(RemoteEntry {
                    name: file_name_of(&path),
                    is_dir,
                    size: if is_dir { None } else { num(&f["contentLength"]) },
                    modified: f["uploadTimestamp"].as_i64().filter(|t| *t > 0).and_then(|t| Utc.timestamp_millis_opt(t).single()),
                    public_url: if is_dir { None } else { Some(self.public_url(ctx, &path)) },
                    path,
                });
            }
            start = v["nextFileName"].as_str().map(str::to_string);
            if start.is_none() {
                break;
            }
            next_page("b2", n, out.len());
        }
        Ok(out)
    }

    pub(super) fn delete(&self, ctx: &UploadContext, name: &str) -> Result<()> {
        let v = self.call(ctx, "b2_list_file_versions", serde_json::json!({"bucketId": self.bucket_id, "startFileName": name, "prefix": name, "maxFileCount": 2}))?;
        // Newest first.
        let mut versions = v["files"].as_array().into_iter().flatten().filter(|f| f["fileName"].as_str() == Some(name));
        let f = versions.next().ok_or_else(|| anyhow!("B2: {name:?} not found"))?;
        let id = f["fileId"].as_str().ok_or_else(|| anyhow!("B2: no file id"))?;
        self.call(ctx, "b2_delete_file_version", serde_json::json!({"fileName": name, "fileId": id}))?;
        // An older version would now be listed and downloadable again. Nobody asked to
        // destroy that one, so it is only hidden (B2 keeps it among the versions).
        if versions.next().is_some_and(|f| f["action"].as_str() == Some("upload")) {
            log::debug!("b2: {name} has an older version, hiding it");
            self.call(ctx, "b2_hide_file", serde_json::json!({"bucketId": self.bucket_id, "fileName": name})).context("the file is deleted, but an older version of it is visible again")?;
        }
        Ok(())
    }

    pub(super) fn download(&self, ctx: &UploadContext, name: &str, dest: &Path) -> Result<()> {
        let url = format!("{}/file/{}/{}", self.download_url, pct(&self.bucket), crate::builtin::storage::encode_key(name));
        http_download(ctx, Request::get(url).header("Authorization", self.token.clone()), dest).context("B2 download")
    }
}
