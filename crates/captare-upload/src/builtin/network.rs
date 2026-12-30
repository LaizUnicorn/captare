//! Network shares and mail: native SMB2/3, shared folders (any mounted path - SMB,
//! NFS, sshfs, …) and email (SMTP).

use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Context, Result};
use captare_core::config::Secrets;

use super::ftp::remote_segments;
use super::storage::LocalFolder;
use crate::http::pct;
use crate::transfer::{self, Unfinished};
use crate::FieldKind::*;
use crate::{has_fields, Category, DataKind, SettingField, UploadContext, UploadData, UploadResult, Uploader};

const ALL_FILES: &[DataKind] = &[DataKind::Image, DataKind::File, DataKind::Text];

// ------------------------------------------------------------------------------ Shared folder

/// ShareX "Shared folder": copy into a local or mounted path (SMB/NFS/sshfs mounts work
/// transparently) and build the URL from an HTTP home path.
pub fn shared_folder() -> LocalFolder {
    LocalFolder {
        id: "shared_folder",
        name: "Shared folder (mounted SMB / NFS / local)",
        dir_label: "Folder (local or mounted share)",
        dir_help: "e.g. /mnt/nas/screenshots, /run/user/1000/gvfs/smb-share:server=nas,share=pub, or an NFS mount point",
        url_help: "Public URL of that folder (optional), e.g. https://files.example.com/shots",
        url_required: false,
    }
}

// ------------------------------------------------------------------------------ SMB

pub struct Smb;

/// Parse `smb://host[:port]/share[/path]` (also `\\host\share\path`).
fn parse_smb(raw: &str) -> Result<(String, u16, String, Vec<String>)> {
    let s = raw.trim().replace('\\', "/");
    let s = s.strip_prefix("smb://").or_else(|| s.strip_prefix("//")).unwrap_or(&s).to_string();
    let mut parts = s.split('/').filter(|p| !p.is_empty());
    let hostport = parts.next().ok_or_else(|| anyhow!("SMB address needs a host"))?;
    let share = parts.next().ok_or_else(|| anyhow!("SMB address needs a share: smb://host/share"))?.to_string();
    let rest: Vec<String> = parts.filter(|p| *p != "." && *p != "..").map(captare_core::fsutil::sanitize_file_name).collect();
    let (host, port) = match hostport.rsplit_once(':') {
        // `[::1]` (bracketed IPv6 without a port) also contains ':'.
        _ if hostport.starts_with('[') && hostport.ends_with(']') => (hostport.to_string(), 445),
        Some((h, p)) if !h.starts_with('[') || h.ends_with(']') => (h.to_string(), p.parse().map_err(|_| anyhow!("invalid SMB port"))?),
        _ => (hostport.to_string(), 445),
    };
    if host.is_empty() || host.contains(['@', ' ']) || share.is_empty() {
        bail!("invalid SMB address {raw:?}");
    }
    Ok((host, port, share, rest))
}

/// How to sign in to the share of the settings.
fn smb_config(ctx: &UploadContext, host: &str, port: u16) -> smb2::ClientConfig {
    smb2::ClientConfig {
        addr: format!("{host}:{port}"),
        timeout: Duration::from_secs(20),
        username: ctx.opt("username"),
        password: ctx.secret("smb", "password").unwrap_or("").to_string(),
        domain: ctx.opt("domain"),
        ..Default::default()
    }
}

/// The names in the folder uploads go to now.
pub(crate) fn smb_names(ctx: &UploadContext) -> Result<Vec<String>> {
    let (host, port, share, mut segs) = parse_smb(&ctx.opt("address"))?;
    crate::http::guard_test_host(&host)?;
    segs.extend(remote_segments(&ctx.opt_explicit("subfolder", "%y-%mo"), &host));
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    rt.block_on(async {
        let mut client = smb2::SmbClient::connect(smb_config(ctx, &host, port)).await.map_err(|e| anyhow!("SMB connect/login failed: {e}"))?;
        let mut tree = client.connect_share(&share).await.map_err(|e| anyhow!("cannot open share {share:?}: {e}"))?;
        let found = client.list_directory(&mut tree, &segs.join("/")).await;
        if let Err(e) = client.disconnect_share(&tree).await {
            log::debug!("smb: disconnecting failed: {e}");
        }
        match found {
            Ok(v) => Ok(v.into_iter().map(|e| e.name).collect()),
            // No folder yet.
            Err(e) if e.kind() == smb2::ErrorKind::NotFound => Ok(Vec::new()),
            Err(e) => Err(anyhow!("cannot list {}: {e}", segs.join("/"))),
        }
    })
}

/// Write `data` as the file `path` on the share.
async fn smb_write(ctx: &UploadContext<'_>, client: &mut smb2::SmbClient, tree: &smb2::Tree, path: &str, data: &UploadData) -> Result<()> {
    let start = Instant::now();
    let mut reader = data.reader()?;
    let total = data.len().unwrap_or(0);
    let mut sent = 0u64;
    let mut err: Option<std::io::Error> = None;
    let mut next = || -> Option<std::result::Result<Vec<u8>, std::io::Error>> {
        if ctx.cancel.load(std::sync::atomic::Ordering::Relaxed) {
            return Some(Err(std::io::Error::other("upload cancelled")));
        }
        let mut buf = vec![0u8; 1024 * 1024];
        match reader.read(&mut buf) {
            Ok(0) => None,
            Ok(n) => {
                buf.truncate(n);
                sent += n as u64;
                (ctx.progress)(sent, total);
                Some(Ok(buf))
            }
            Err(e) => {
                err = Some(std::io::Error::new(e.kind(), e.to_string()));
                Some(Err(e))
            }
        }
    };
    log::debug!("smb: storing {path} ({total} bytes)");
    let written = client.write_file_streamed(tree, path, &mut next).await;
    // This computer's side: the file can't be read, or was changed.
    if let Some(e) = err {
        return Err(e.into());
    }
    let written = written.inspect_err(|e| log::debug!("smb: writing failed after {} ms ({:?})", start.elapsed().as_millis(), e.kind())).context("SMB write failed")?;
    log::debug!("smb: {written} bytes stored in {} ms", start.elapsed().as_millis());
    super::check_stored("The network share", Some(sent), Some(written))
}

impl Uploader for Smb {
    fn id(&self) -> String {
        "smb".into()
    }
    fn name(&self) -> String {
        "SMB / Windows share".into()
    }
    fn kinds(&self) -> Vec<DataKind> {
        ALL_FILES.to_vec()
    }
    fn category(&self) -> Category {
        Category::SelfHosted
    }
    fn fields(&self) -> Vec<SettingField> {
        vec![
            SettingField::new("address", "Share", Text).help("smb://server/share/optional/path (SMB2/3, signing and encryption supported)"),
            SettingField::new("username", "Username", Text),
            SettingField::new("password", "Password", Secret),
            SettingField::new("domain", "Domain / Workgroup (optional)", Text),
            SettingField::new("subfolder", "Sub-folder", Text).default("%y-%mo"),
            SettingField::new("http_home", "Public URL of the Share (optional)", Text).help("e.g. https://files.example.com - sub-folder and file name are appended."),
        ]
    }
    fn is_configured(&self, o: &toml::Table, s: &Secrets) -> bool {
        has_fields("smb", o, s, &[], &["address"])
    }
    fn upload(&self, ctx: &UploadContext, data: &UploadData) -> Result<UploadResult> {
        let (host, port, share, base_path) = parse_smb(&ctx.opt("address"))?;
        crate::http::guard_test_host(&host)?;
        let mut segs = base_path;
        segs.extend(remote_segments(&ctx.opt_explicit("subfolder", "%y-%mo"), &host));
        let file = captare_core::fsutil::sanitize_file_name(data.name());
        let cfg = smb_config(ctx, &host, port);
        let start = Instant::now();
        let ms = || start.elapsed().as_millis();
        let account = if cfg.username.is_empty() { "a guest" } else { &cfg.username };
        let domain = if cfg.domain.is_empty() { "no domain".to_string() } else { format!("domain {}", cfg.domain) };
        log::debug!("smb: connecting to {} as {account} ({domain}, {} password)", cfg.addr, if cfg.password.is_empty() { "without a" } else { "with a" });
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
        let target = rt.block_on(async {
            let mut client = smb2::SmbClient::connect(cfg)
                .await
                .inspect_err(|e| log::debug!("smb: connecting or signing in failed after {} ms ({:?})", ms(), e.kind()))
                .map_err(|e| anyhow!("SMB connect/login failed: {e}"))?;
            if let Some(p) = client.params() {
                let s = client.session();
                log::debug!("smb: signed in after {} ms, {}, signing {}, encryption {} ({:?})", ms(), p.dialect, s.should_sign, s.should_encrypt, p.cipher);
            }
            let tree = client
                .connect_share(&share)
                .await
                .inspect_err(|e| log::debug!("smb: share {share} refused ({:?})", e.kind()))
                .map_err(|e| anyhow!("cannot open share {share:?}: {e}"))?;
            log::debug!("smb: share {share} open");
            let mut dir = String::new();
            for s in &segs {
                dir = if dir.is_empty() { s.clone() } else { format!("{dir}/{s}") };
                // Ignore "already exists".
                match client.create_directory(&tree, &dir).await {
                    Ok(_) => log::debug!("smb: created folder {dir}"),
                    Err(e) if e.kind() == smb2::ErrorKind::AlreadyExists => log::debug!("smb: folder {dir} exists"),
                    Err(e) => log::debug!("smb: creating folder {dir} failed, going on: {e}"),
                }
            }
            let in_dir = |name: &str| if dir.is_empty() { name.to_string() } else { format!("{dir}/{name}") };
            let path = in_dir(&file);
            let server = format!("smb {host}:{port}/{share}");
            let unfinished = Unfinished::name(&format!("{server}/{dir}"), &file);
            let refused = |e: &smb2::Error| matches!(e.kind(), smb2::ErrorKind::AccessDenied | smb2::ErrorKind::InvalidName | smb2::ErrorKind::Unsupported);
            let mut done = false;
            if !transfer::stores_directly(&server) {
                let part = in_dir(&unfinished.name);
                match smb_write(ctx, &mut client, &tree, &part, data).await {
                    Ok(()) => match client.rename_with(&tree, &part, &path, smb2::RenameOptions::new().replace_if_exists(true)).await {
                        Ok(()) => done = true,
                        Err(e) if refused(&e) => log::debug!("smb: renaming {part} refused ({:?}): {e}", e.kind()),
                        Err(e) => return Err(e).context("SMB: cannot give the file its name"),
                    },
                    // The name is refused; anything else is this upload's problem.
                    Err(e) if e.downcast_ref::<smb2::Error>().is_some_and(refused) => log::debug!("smb: cannot store {part}: {e:#}"),
                    Err(e) => {
                        if let Err(e) = client.delete_file(&tree, &part).await {
                            log::debug!("smb: {part} stays: {e}");
                        }
                        return Err(e);
                    }
                }
                if !done {
                    if let Err(e) = client.delete_file(&tree, &part).await {
                        log::debug!("smb: {part} stays: {e}");
                    }
                    transfer::store_directly(&server);
                }
            }
            if !done {
                smb_write(ctx, &mut client, &tree, &path, data).await?;
            }
            log::debug!("smb: {path} is in its place after {} ms", ms());
            match client.disconnect_share(&tree).await {
                Ok(_) => log::debug!("smb: disconnected"),
                Err(e) => log::debug!("smb: disconnecting failed: {e}"),
            }
            Ok::<String, anyhow::Error>(path)
        })?;
        let home = ctx.opt("http_home");
        let mut r = UploadResult { host: "SMB".into(), response: format!("Saved to smb://{host}/{share}/{target}"), ..Default::default() };
        // The share is taken from the settings when deleting: a path is all that is kept.
        r.handle = crate::remote::handle([("share", Some(share.clone())), ("path", Some(target.clone()))]);
        if !home.trim().is_empty() {
            let enc = target.split('/').map(pct).collect::<Vec<_>>().join("/");
            r.url = Some(format!("{}/{enc}", super::base(&home)));
        }
        Ok(r)
    }
    fn remote_actions(&self, r: &crate::remote::Remote) -> Vec<crate::remote::RemoteAction> {
        if r.get("path").is_some() { vec![crate::remote::RemoteAction::Delete] } else { vec![] }
    }
    fn remote_action(&self, ctx: &UploadContext, r: &crate::remote::Remote, _: crate::remote::RemoteAction) -> Result<crate::remote::Done> {
        let (host, port, share, _) = parse_smb(&ctx.opt("address"))?;
        crate::http::guard_test_host(&host)?;
        // Only on the share it was stored on: the settings may point elsewhere now.
        if r.get("share").is_some_and(|s| !s.eq_ignore_ascii_case(&share)) {
            bail!("the SMB settings point to another share now");
        }
        let path = r.need("path")?.to_string();
        if path.split('/').any(|s| s == ".." || s.is_empty()) {
            bail!("invalid SMB path");
        }
        let cfg = smb_config(ctx, &host, port);
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
        rt.block_on(async {
            let mut client = smb2::SmbClient::connect(cfg).await.map_err(|e| anyhow!("SMB connect/login failed: {e}"))?;
            let tree = client.connect_share(&share).await.map_err(|e| anyhow!("cannot open share {share:?}: {e}"))?;
            let gone = match client.delete_file(&tree, &path).await {
                Ok(()) => Ok(()),
                // Deleted already.
                Err(e) if e.kind() == smb2::ErrorKind::NotFound => Ok(()),
                Err(e) => Err(anyhow!("cannot delete {path}: {e}")),
            };
            if let Err(e) = client.disconnect_share(&tree).await {
                log::debug!("smb: disconnecting failed: {e}");
            }
            gone
        })?;
        Ok(crate::remote::Done::Done)
    }
}

// ------------------------------------------------------------------------------ Email

pub struct Email;

impl Uploader for Email {
    fn id(&self) -> String {
        "email".into()
    }
    fn name(&self) -> String {
        "Email (SMTP)".into()
    }
    fn kinds(&self) -> Vec<DataKind> {
        ALL_FILES.to_vec()
    }
    fn category(&self) -> Category {
        Category::Other
    }
    fn fields(&self) -> Vec<SettingField> {
        vec![
            SettingField::new("server", "SMTP Server", Text).help("e.g. smtp.gmail.com (use an app password)"),
            SettingField::new("port", "Port", Number).help("465 = TLS, 587 = STARTTLS"),
            SettingField::new("security", "Security", Choice(vec!["TLS".into(), "STARTTLS".into(), "None".into()]))
                .default("STARTTLS")
                .help("\"None\" (unencrypted, e.g. a local relay on port 25) also needs \"Allow Insecure HTTP\" in the upload settings."),
            SettingField::new("username", "Username", Text),
            SettingField::new("password", "Password", Secret),
            SettingField::new("from", "From", Text),
            SettingField::new("to", "To", Text).help("Comma-separated recipients"),
            SettingField::new("subject", "Subject", Text).default("Captare: %y-%mo-%d %h:%mi"),
            SettingField::new("body", "Message", Multiline).default("Sent with Captare."),
        ]
    }
    fn is_configured(&self, o: &toml::Table, s: &Secrets) -> bool {
        has_fields("email", o, s, &[], &["server", "from", "to"])
    }
    fn upload(&self, ctx: &UploadContext, data: &UploadData) -> Result<UploadResult> {
        use lettre::message::{header::ContentType, Attachment, Mailbox, MultiPart, SinglePart};
        use lettre::transport::smtp::authentication::Credentials;
        use lettre::{SmtpTransport, Transport};
        let from: Mailbox = ctx.opt("from").trim().parse().context("invalid From address")?;
        let subject = captare_core::naming::expand(&ctx.opt_or("subject", "Captare"), &Default::default());
        let mut b = lettre::Message::builder().from(from).subject(subject.chars().filter(|c| !c.is_control()).collect::<String>());
        let mut n = 0;
        for to in ctx.opt("to").split([',', ';']).map(str::trim).filter(|t| !t.is_empty()) {
            b = b.to(to.parse().with_context(|| format!("invalid recipient {to:?}"))?);
            n += 1;
        }
        if n == 0 {
            bail!("no recipients");
        }
        let bytes = match data {
            UploadData::File { path, .. } => {
                if std::fs::metadata(path)?.len() > 25 * 1024 * 1024 {
                    bail!("attachments are limited to 25 MB");
                }
                std::fs::read(path)?
            }
            UploadData::Bytes { data, .. } => data.as_ref().clone(),
            UploadData::Text { text, .. } => text.clone().into_bytes(),
            UploadData::Url(u) => u.clone().into_bytes(),
        };
        let ct = ContentType::parse(data.mime()).unwrap_or(ContentType::parse("application/octet-stream").expect("valid"));
        let msg = b.multipart(
            MultiPart::mixed()
                .singlepart(SinglePart::plain(ctx.opt_or("body", "Sent with Captare.")))
                .singlepart(Attachment::new(data.name().to_string()).body(bytes, ct)),
        )?;
        let server = ctx.opt("server");
        let security = ctx.opt_or("security", "STARTTLS");
        let mut t = if security.eq_ignore_ascii_case("TLS") {
            SmtpTransport::relay(server.trim())?
        } else if security.eq_ignore_ascii_case("None") {
            // Same rule as plain-HTTP uploads: the message (and password) travel
            // unencrypted, so only to a local relay or with the explicit opt-in.
            let local = url::Url::parse(&format!("http://{}/", server.trim())).is_ok_and(|u| crate::http::is_local_host(&u));
            if !ctx.settings.allow_insecure_http && !local {
                bail!("unencrypted SMTP needs \"Allow Insecure HTTP\" in the upload settings");
            }
            SmtpTransport::builder_dangerous(server.trim()).port(25)
        } else {
            SmtpTransport::starttls_relay(server.trim())?
        };
        // After the checks above (they say more), before anything connects.
        crate::http::guard_test_host(server.trim().split(':').next().unwrap_or_default())?;
        let port = ctx.opt("port");
        if let Ok(p) = port.trim().parse::<u16>() {
            t = t.port(p);
        } else if !port.trim().is_empty() {
            log::warn!("smtp: port {port:?} is not a port number, using the default one");
        }
        let user = ctx.opt("username");
        log::debug!(
            "smtp: connecting to {} (port {}, {security}, {}), {n} recipients, attachment of {} bytes",
            server.trim(),
            if port.trim().is_empty() { "default" } else { port.trim() },
            if user.trim().is_empty() { "no sign-in".to_string() } else { format!("signing in as {user}") },
            data.len().unwrap_or(0)
        );
        if !user.trim().is_empty() {
            t = t.credentials(Credentials::new(user, ctx.secret("email", "password").unwrap_or("").to_string()));
        }
        let start = Instant::now();
        let answer = t
            .timeout(Some(Duration::from_secs(ctx.settings.timeout_secs.clamp(5, 600))))
            .build()
            .send(&msg)
            .inspect_err(|e| {
                let code = e.status().map_or("no reply code".to_string(), |c| format!("reply code {c}"));
                let kind = if e.is_tls() {
                    "TLS problem"
                } else if e.is_timeout() {
                    "timeout"
                } else if e.is_transient() {
                    "refused for now"
                } else if e.is_permanent() {
                    "refused"
                } else {
                    let mut cause = std::error::Error::source(e);
                    loop {
                        match cause {
                            Some(c) => match c.downcast_ref::<std::io::Error>() {
                                Some(io) => break crate::http::io_problem(io),
                                None => cause = c.source(),
                            },
                            None => break "connection problem",
                        }
                    }
                };
                log::debug!("smtp: failed after {} ms, {kind} ({code})", start.elapsed().as_millis());
            })
            .map_err(|e| anyhow!("sending mail failed: {e}"))?;
        log::debug!("smtp: sent in {} ms, reply {} {}", start.elapsed().as_millis(), answer.code(), crate::http::snippet(answer.first_line().unwrap_or_default()));
        Ok(UploadResult { host: "Email".into(), response: format!("Sent to {n} recipient(s)"), ..Default::default() })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn smb_addresses() {
        assert_eq!(parse_smb("smb://nas/pub/a/b").unwrap(), ("nas".into(), 445, "pub".into(), vec!["a".into(), "b".into()]));
        assert_eq!(parse_smb("\\\\nas\\pub").unwrap().2, "pub");
        assert_eq!(parse_smb("smb://nas:1445/pub/../x").unwrap(), ("nas".into(), 1445, "pub".into(), vec!["x".into()]));
        assert!(parse_smb("smb://nas").is_err());
        assert!(parse_smb("smb://user@nas/pub").is_err());
        // Bracketed IPv6, with and without a port.
        assert_eq!(parse_smb("smb://[fe80::1]/pub").unwrap().0, "[fe80::1]");
        assert_eq!(parse_smb("smb://[fe80::1]:1445/pub").unwrap().1, 1445);
    }

    #[test]
    fn email_requires_recipients() {
        let mut env = crate::mock::Env::new();
        env.options.insert("server".into(), "127.0.0.1".into());
        env.options.insert("from".into(), "a@b.c".into());
        env.options.insert("to".into(), " ; ".into());
        let d = UploadData::Text { text: "x".into(), name: "a.txt".into() };
        assert!(Email.upload(&env.ctx(), &d).unwrap_err().to_string().contains("recipient"));
    }
}
