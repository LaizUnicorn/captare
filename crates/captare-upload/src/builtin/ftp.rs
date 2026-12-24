//! ShareX's "FTP" account: FTP, FTPS (explicit/implicit TLS) and SFTP, with a
//! name-template sub-folder and an HTTP home path for the public URL.
//!
//! Security: TLS certificates are verified against the Mozilla roots unless the user
//! explicitly opts out; SFTP pins the server host key on first use (TOFU) and refuses
//! to connect if it ever changes.

use std::io::Read;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Result};
use captare_core::config::Secrets;
use captare_core::naming::{self, NameContext};

use crate::http::{io_problem, pct, snippet};
use crate::transfer::{self, Unfinished};
use crate::FieldKind::*;
use crate::{has_fields, Category, DataKind, SettingField, UploadContext, UploadData, UploadResult, Uploader};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Protocol {
    Ftp,
    FtpsExplicit,
    FtpsImplicit,
    Sftp,
}

impl Protocol {
    pub(crate) fn parse(s: &str) -> Result<Protocol> {
        Ok(match s.trim().to_ascii_lowercase().as_str() {
            "ftp" => Protocol::Ftp,
            "ftps" | "ftps (explicit)" | "ftpes" => Protocol::FtpsExplicit,
            "ftps (implicit)" | "ftps-implicit" => Protocol::FtpsImplicit,
            // Unset = SFTP, matching the default the settings form shows; falling back
            // to cleartext FTP would silently send the password unencrypted.
            "" | "sftp" => Protocol::Sftp,
            other => bail!("unknown FTP protocol {other:?}"),
        })
    }
    fn default_port(self) -> u16 {
        match self {
            Protocol::Ftp | Protocol::FtpsExplicit => 21,
            Protocol::FtpsImplicit => 990,
            Protocol::Sftp => 22,
        }
    }
}

/// Remote directory segments from the sub-folder template (`%host` = host).
pub(crate) fn remote_segments(template: &str, host: &str) -> Vec<String> {
    naming::expand(&template.replace("%host", host), &NameContext::default())
        .split(['/', '\\'])
        .filter(|s| !s.is_empty() && *s != "." && *s != "..")
        .map(captare_core::fsutil::sanitize_file_name)
        .collect()
}

/// Whether the sub-folder setting is a path from the server's root (`/var/www/img`)
/// instead of below the login folder.
pub(crate) fn is_absolute(options: &toml::Table) -> bool {
    crate::option_str(options, "subfolder").trim_start().starts_with('/')
}

/// Public URL per ShareX: HttpHomePath (+ sub-folder when enabled) + file name;
/// without a home path, `<browser protocol>://host/<sub-folder>/<file>`.
pub(crate) fn public_url(home: &str, host: &str, browser_protocol: &str, segs: &[String], file: &str, auto_add_subfolder: bool, no_ext: bool) -> String {
    let file = if no_ext { std::path::Path::new(file).file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default() } else { file.to_string() };
    let enc_file = pct(&file);
    let sub: Vec<String> = segs.iter().map(|s| pct(s)).collect();
    let home = naming::expand(&home.replace("%host", host), &NameContext::default());
    let home = home.trim().trim_end_matches('/');
    let mut parts: Vec<String> = Vec::new();
    if home.is_empty() {
        parts.push(format!("{browser_protocol}://{host}"));
        parts.extend(sub);
    } else {
        let h = if home.contains("://") { home.to_string() } else { format!("{browser_protocol}://{home}") };
        parts.push(h);
        if auto_add_subfolder {
            parts.extend(sub);
        }
    }
    parts.push(enc_file);
    parts.join("/")
}

pub struct Ftp;

impl Uploader for Ftp {
    fn id(&self) -> String {
        "ftp".into()
    }
    fn name(&self) -> String {
        "FTP / FTPS / SFTP".into()
    }
    fn kinds(&self) -> Vec<DataKind> {
        vec![DataKind::Image, DataKind::File, DataKind::Text]
    }
    fn category(&self) -> Category {
        Category::SelfHosted
    }
    fn fields(&self) -> Vec<SettingField> {
        vec![
            SettingField::new("protocol", "Protocol", Choice(vec!["FTP".into(), "FTPS (explicit)".into(), "FTPS (implicit)".into(), "SFTP".into()])).default("SFTP"),
            SettingField::new("host", "Host", Text).help("e.g. ftp.example.com"),
            SettingField::new("port", "Port", Number).help("Empty = 21 (FTP/FTPS explicit), 990 (implicit), 22 (SFTP)"),
            SettingField::new("username", "Username", Text),
            SettingField::new("password", "Password", Secret),
            SettingField::new("key_path", "SFTP Private Key (optional)", FilePath).help("OpenSSH private key file; used instead of the password."),
            SettingField::new("key_passphrase", "Key Passphrase", Secret),
            SettingField::new("subfolder", "Sub-folder", Text).default("%y-%mo").help("Remote folder; name tokens like %y, %mo, %d and %host work. Starts in the login folder, or at the server's root with a leading /."),
            SettingField::new("http_home", "HTTP Home Path", Text).help("URL = HTTP home path + sub-folder + file name. Empty = <protocol>://host/sub-folder/file. %host = host."),
            SettingField::new("http_home_add_subfolder", "Add Sub-folder to HTTP Home Path", Bool).default("true"),
            SettingField::new("http_no_extension", "Remove File Extension from URL", Bool).default("false"),
            SettingField::new("browser_protocol", "Browser Protocol", Choice(vec!["https".into(), "http".into(), "ftp".into(), "ftps".into()])).default("https"),
            SettingField::new("active_mode", "Active Mode (FTP)", Bool).default("false").help("Off = passive mode, which works behind NAT."),
            SettingField::new("accept_invalid_certs", "Accept Invalid TLS Certificates (FTPS)", Bool)
                .default("false")
                .help("DANGEROUS: disables certificate verification and allows man-in-the-middle attacks. Only for self-signed test servers."),
            // Stored as a secret so the field shows (and can clear) the fingerprint that is
            // pinned automatically on first connect (`ftp.host_key`).
            SettingField::new("host_key", "SFTP Host Key Fingerprint", Secret).help("Pinned automatically on first connect (SHA256:…). Clear it if the server's key legitimately changed."),
        ]
    }
    fn is_configured(&self, o: &toml::Table, s: &Secrets) -> bool {
        has_fields("ftp", o, s, &[], &["host", "username"])
    }
    fn upload(&self, ctx: &UploadContext, data: &UploadData) -> Result<UploadResult> {
        let proto = Protocol::parse(&ctx.opt("protocol"))?;
        let host = ctx.opt("host").trim().to_string();
        if host.is_empty() || host.contains(['/', ' ', '@']) {
            bail!("invalid FTP host {host:?}");
        }
        let port: u16 = match ctx.opt("port").trim() {
            "" => proto.default_port(),
            p => p.parse().map_err(|_| anyhow!("invalid port {p:?}"))?,
        };
        let user = ctx.opt("username");
        let segs = remote_segments(&ctx.opt_explicit("subfolder", "%y-%mo"), &host);
        let file = captare_core::fsutil::sanitize_file_name(data.name());
        let mut updated = Vec::new();
        match proto {
            Protocol::Sftp => {
                if let Some(fp) = sftp_upload(ctx, &host, port, &user, &segs, &file, data)? {
                    // TOFU: remember the host key for next time. Stored as a secret so the
                    // app persists it alongside tokens; the option stays the source of truth
                    // when the user pins it manually.
                    updated.push(("ftp.host_key".into(), fp));
                }
            }
            _ => ftp_upload(ctx, proto, &host, port, &user, &segs, &file, data)?,
        }
        let url = public_url(
            &ctx.opt("http_home"),
            &host,
            &ctx.opt_or("browser_protocol", "https"),
            &segs,
            &file,
            ctx.opt_bool("http_home_add_subfolder", true),
            ctx.opt_bool("http_no_extension", false),
        );
        let mut r = UploadResult::with_url("FTP", url, "");
        r.updated_secrets = updated;
        // Its path in the remote browser.
        let mut path = segs.clone();
        path.push(file.clone());
        r.handle = crate::remote::handle([("path", Some(path.join("/")))]);
        Ok(r)
    }
}

/// Reads while reporting progress and honouring cancellation.
struct Progress<'a, R> {
    inner: R,
    sent: u64,
    total: u64,
    ctx: &'a UploadContext<'a>,
}

impl<R: Read> Read for Progress<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.ctx.cancel.load(std::sync::atomic::Ordering::Relaxed) {
            return Err(std::io::Error::other("upload cancelled"));
        }
        let n = self.inner.read(buf)?;
        self.sent += n as u64;
        (self.ctx.progress)(self.sent, self.total);
        Ok(n)
    }
}

fn tls_config(accept_invalid: bool) -> Arc<rustls::ClientConfig> {
    // Post-quantum key exchange first, like every other connection (http::tls_provider).
    let provider = crate::http::tls_provider();
    let builder = rustls::ClientConfig::builder_with_provider(provider.clone()).with_safe_default_protocol_versions().expect("aws-lc-rs supports TLS 1.2/1.3");
    let cfg = if accept_invalid {
        builder.dangerous().with_custom_certificate_verifier(Arc::new(NoVerify(provider))).with_no_client_auth()
    } else {
        let mut roots = rustls::RootCertStore::empty();
        roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
        builder.with_root_certificates(roots).with_no_client_auth()
    };
    Arc::new(cfg)
}

/// Connection parameters shared by uploads and the remote browser.
pub(crate) struct Target {
    pub proto: Protocol,
    pub host: String,
    pub port: u16,
    pub user: String,
}

impl Target {
    pub(crate) fn from_ctx(ctx: &UploadContext) -> Result<Target> {
        let proto = Protocol::parse(&ctx.opt("protocol"))?;
        let host = ctx.opt("host").trim().to_string();
        if host.is_empty() || host.contains(['/', ' ', '@']) {
            bail!("invalid FTP host {host:?}");
        }
        let port: u16 = match ctx.opt("port").trim() {
            "" => proto.default_port(),
            p => p.parse().map_err(|_| anyhow!("invalid port {p:?}"))?,
        };
        Ok(Target { proto, host, port, user: ctx.opt("username") })
    }
}

/// No read or write on `s` may take longer than the upload timeout (without this a silent
/// server blocks forever).
pub(crate) fn limit_stalls(s: &std::net::TcpStream, ctx: &UploadContext) -> std::io::Result<()> {
    let t = Some(crate::http::stall_timeout(ctx.settings));
    s.set_read_timeout(t)?;
    s.set_write_timeout(t)
}

/// [`limit_stalls`] on every connection before its TLS handshake: in active mode the library
/// accepts the data connection itself, without limits.
#[derive(Debug)]
struct LimitedTls {
    inner: suppaftp::RustlsConnector,
    stall: Duration,
}

impl suppaftp::TlsConnector for LimitedTls {
    type Stream = <suppaftp::RustlsConnector as suppaftp::TlsConnector>::Stream;

    fn connect(&self, domain: &str, s: std::net::TcpStream) -> suppaftp::FtpResult<Self::Stream> {
        log::debug!("ftp: starting TLS with {domain} ({})", s.peer_addr().map_or("unknown address".to_string(), |a| a.to_string()));
        s.set_read_timeout(Some(self.stall)).and_then(|()| s.set_write_timeout(Some(self.stall))).map_err(suppaftp::FtpError::ConnectionError)?;
        self.inner.connect(domain, s)
    }
}

/// Say where an FTP session stopped and why.
pub(crate) fn log_ftp_error(step: &str, e: &suppaftp::FtpError) {
    use suppaftp::FtpError::*;
    match e {
        ConnectionError(io) => log::debug!("ftp: {step} failed, {}: {io}", io_problem(io)),
        SecureError(t) => log::debug!("ftp: {step} failed, TLS problem: {t}"),
        UnexpectedResponse(r) => log::debug!("ftp: {step} refused by the server: {}", snippet(&r.to_string())),
        e => log::debug!("ftp: {step} failed: {e}"),
    }
}

/// End an FTP session; what it was for is done by now.
pub(crate) fn ftp_quit(ftp: &mut suppaftp::RustlsFtpStream) {
    match ftp.quit() {
        Ok(()) => log::debug!("ftp: disconnected"),
        Err(e) => log_ftp_error("QUIT", &e),
    }
}

/// The TLS version, cipher and key exchange of a data connection that was used.
pub(crate) fn log_data_tls<T>(data: &mut suppaftp::DataStream<T>)
where
    T: suppaftp::TlsStream<InnerStream = rustls::StreamOwned<rustls::ClientConnection, std::net::TcpStream>>,
{
    if let suppaftp::DataStream::Ssl(s) = data {
        let c = &s.mut_ref().conn;
        log::debug!(
            "ftp: data connection secured with {:?}, {:?}, key exchange {:?}",
            c.protocol_version(),
            c.negotiated_cipher_suite().map(|s| s.suite()),
            c.negotiated_key_exchange_group().map(|g| g.name())
        );
    }
}

/// Connect to the first of `addrs` that answers (a name can have an IPv6 and an IPv4
/// address with the server on only one of them).
fn connect_any(addrs: &[std::net::SocketAddr]) -> Result<std::net::TcpStream> {
    let mut last = None;
    for addr in addrs {
        let start = Instant::now();
        match std::net::TcpStream::connect_timeout(addr, Duration::from_secs(20)) {
            Ok(s) => return Ok(s),
            Err(e) => {
                log::debug!("ftp: {addr} failed after {} ms, {}", start.elapsed().as_millis(), io_problem(&e));
                last = Some(e);
            }
        }
    }
    Err(last.map_or_else(|| anyhow!("the server name has no address"), |e| anyhow!("FTP connect failed: {e}")))
}

/// Connect, secure (FTPS), set the transfer mode, log in and switch to binary.
pub(crate) fn ftp_connect(ctx: &UploadContext, proto: Protocol, host: &str, port: u16, user: &str) -> Result<suppaftp::RustlsFtpStream> {
    use suppaftp::{Mode, RustlsConnector, RustlsFtpStream};
    crate::http::guard_test_host(host)?;
    let start = Instant::now();
    let addrs: Vec<_> =
        std::net::ToSocketAddrs::to_socket_addrs(&(host, port)).inspect_err(|e| log::debug!("ftp: looking up {host} failed, {}: {e}", io_problem(e)))?.collect();
    log::debug!("ftp: {host} is {addrs:?}, connecting ({proto:?})");
    if proto != Protocol::Ftp && ctx.opt_bool("accept_invalid_certs", false) {
        log::warn!("ftp: the certificate of {host} is not checked (\"Accept invalid TLS certificates\" is on)");
    }
    let stall = crate::http::stall_timeout(ctx.settings);
    let tls = LimitedTls { inner: RustlsConnector::from(tls_config(ctx.opt_bool("accept_invalid_certs", false))), stall };
    let s = connect_any(&addrs)?;
    limit_stalls(&s, ctx)?;
    let mut ftp = match proto {
        Protocol::FtpsImplicit => {
            RustlsFtpStream::connect_secure_implicit_with_stream(s, tls, host).inspect_err(|e| log_ftp_error("implicit TLS", e)).map_err(|e| anyhow!("FTPS connect failed: {e}"))?
        }
        _ => {
            let ftp = RustlsFtpStream::connect_with_stream(s).inspect_err(|e| log_ftp_error("greeting", e)).map_err(|e| anyhow!("FTP connect failed: {e}"))?;
            if proto == Protocol::FtpsExplicit {
                ftp.into_secure(tls, host).inspect_err(|e| log_ftp_error("AUTH TLS", e)).map_err(|e| anyhow!("FTPS (AUTH TLS) failed: {e}"))?
            } else {
                ftp
            }
        }
    };
    log::debug!("ftp: {host}:{port} connected in {} ms, greeting: {}", start.elapsed().as_millis(), snippet(ftp.get_welcome_msg().unwrap_or("none")));
    ftp = ftp.passive_stream_builder(move |addr| {
        log::debug!("ftp: opening the data connection to {addr}");
        let open = || {
            let s = std::net::TcpStream::connect_timeout(&addr, Duration::from_secs(20))?;
            s.set_read_timeout(Some(stall))?;
            s.set_write_timeout(Some(stall))?;
            Ok(s)
        };
        open().map_err(suppaftp::FtpError::ConnectionError)
    });
    if ctx.opt_bool("active_mode", false) {
        ftp = ftp.active_mode(Duration::from_secs(30));
    } else {
        ftp.set_mode(Mode::ExtendedPassive);
        ftp.set_passive_nat_workaround(true);
    }
    let pass = ctx.secret("ftp", "password").unwrap_or("");
    let mode = if ctx.opt_bool("active_mode", false) { "active" } else { "passive" };
    log::debug!("ftp: signing in as {user} ({} password), {mode} mode", if pass.is_empty() { "without a" } else { "with a" });
    ftp.login(user, pass).inspect_err(|e| log_ftp_error("sign-in", e)).map_err(|e| anyhow!("FTP login failed: {e}"))?;
    ftp.transfer_type(suppaftp::types::FileType::Binary).inspect_err(|e| log_ftp_error("binary mode", e)).map_err(|e| anyhow!("{e}"))?;
    log::debug!("ftp: signed in after {} ms", start.elapsed().as_millis());
    Ok(ftp)
}

#[allow(clippy::too_many_arguments)]
fn ftp_upload(ctx: &UploadContext, proto: Protocol, host: &str, port: u16, user: &str, segs: &[String], file: &str, data: &UploadData) -> Result<()> {
    let mut ftp = ftp_connect(ctx, proto, host, port, user)?;
    if is_absolute(ctx.options) {
        ftp.cwd("/").map_err(|e| anyhow!("cannot enter the server's root folder: {e}"))?;
    }
    for s in segs {
        // Ignore "already exists"; the cwd that follows is authoritative.
        match ftp.mkdir(s) {
            Ok(()) => log::debug!("ftp: created folder {s}"),
            Err(e) => log::debug!("ftp: folder {s} not created, it probably exists: {}", snippet(&e.to_string())),
        }
        ftp.cwd(s).map_err(|e| anyhow!("cannot enter remote folder {s:?}: {e}"))?;
    }
    let server = format!("ftp {host}:{port}");
    let unfinished = Unfinished::name(&format!("{server}/{}", segs.join("/")), file);
    if !transfer::stores_directly(&server) {
        match ftp_store(&mut ftp, ctx, segs, &unfinished.name, data)? {
            Some(()) if ftp_into_place(&mut ftp, &unfinished.name, file)? => {
                ftp_quit(&mut ftp);
                return Ok(());
            }
            Some(()) => {
                if let Err(e) = ftp.rm(&unfinished.name) {
                    log_ftp_error("DELE", &e);
                }
            }
            None => {}
        }
        transfer::store_directly(&server);
    }
    ftp_store(&mut ftp, ctx, segs, file, data)?.ok_or_else(|| anyhow!("FTP upload failed: the server refused the file"))?;
    ftp_quit(&mut ftp);
    Ok(())
}

/// Whether the server itself said no (the connection still works).
fn ftp_refused(e: &suppaftp::FtpError) -> bool {
    matches!(e, suppaftp::FtpError::UnexpectedResponse(_))
}

/// Store `data` as `name` in the current folder and check its size there. `None`: the
/// server doesn't take a file with that name.
fn ftp_store(ftp: &mut suppaftp::RustlsFtpStream, ctx: &UploadContext, segs: &[String], name: &str, data: &UploadData) -> Result<Option<()>> {
    let mut r = Progress { inner: data.reader()?, sent: 0, total: data.len().unwrap_or(0), ctx };
    let start = Instant::now();
    log::debug!("ftp: storing {name} in {:?} ({} bytes)", segs.join("/"), r.total);
    let mut out = match ftp.put_with_stream(name).inspect_err(|e| log_ftp_error("STOR", e)) {
        Err(e) if ftp_refused(&e) && name.ends_with(".part") => return Ok(None),
        out => out.map_err(|e| anyhow!("FTP upload failed: {e}"))?,
    };
    limit_stalls(out.get_ref().get_ref(), ctx)?;
    let copied = std::io::copy(&mut r, &mut out);
    copied
        .inspect_err(|e| log::debug!("ftp: transfer stopped after {} of {} bytes ({} ms), {}", r.sent, r.total, start.elapsed().as_millis(), io_problem(e)))
        .map_err(|e| anyhow!("FTP upload failed: {e}"))?;
    log_data_tls(out.get_mut());
    out.finish().inspect_err(|e| log_ftp_error("end of the transfer", e)).map_err(|e| anyhow!("FTP upload failed: {e}"))?;
    log::debug!("ftp: {} bytes stored in {} ms", r.sent, start.elapsed().as_millis());
    // SIZE is an extension: a server without it just isn't asked further.
    let stored = ftp.size(name).inspect_err(|e| log::debug!("ftp: the server doesn't tell the size: {}", snippet(&e.to_string()))).ok();
    super::check_stored("The FTP server", Some(r.sent), stored.map(|n| n as u64))?;
    Ok(Some(()))
}

/// Give the finished upload `from` its name. `false`: the server can't do that; what was
/// there is still there.
fn ftp_into_place(ftp: &mut suppaftp::RustlsFtpStream, from: &str, to: &str) -> Result<bool> {
    let mut rename = |a: &str, b: &str| match ftp.rename(a, b).inspect_err(|e| log_ftp_error("renaming", e)) {
        Ok(()) => Ok(true),
        Err(e) if ftp_refused(&e) => Ok(false),
        Err(e) => Err(anyhow!("FTP upload failed: {e}")),
    };
    // Most servers replace a file of that name.
    if rename(from, to)? {
        return Ok(true);
    }
    // The others need it out of the way; it goes only once the new one is there.
    let old = format!(".{to}.old");
    if !rename(to, &old)? {
        return Ok(false);
    }
    if rename(from, to)? {
        if let Err(e) = ftp.rm(&old) {
            log_ftp_error("DELE", &e);
        }
        return Ok(true);
    }
    if !rename(&old, to)? {
        bail!("the FTP server renamed {to} to {old} but not back");
    }
    Ok(false)
}

/// Accepts any certificate (opt-in for self-signed FTPS servers only).
#[derive(Debug)]
struct NoVerify(Arc<rustls::crypto::CryptoProvider>);

impl rustls::client::danger::ServerCertVerifier for NoVerify {
    fn verify_server_cert(
        &self,
        _: &rustls::pki_types::CertificateDer<'_>,
        _: &[rustls::pki_types::CertificateDer<'_>],
        _: &rustls::pki_types::ServerName<'_>,
        _: &[u8],
        _: rustls::pki_types::UnixTime,
    ) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
        Ok(rustls::client::danger::ServerCertVerified::assertion())
    }
    fn verify_tls12_signature(
        &self,
        m: &[u8],
        c: &rustls::pki_types::CertificateDer<'_>,
        d: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(m, c, d, &self.0.signature_verification_algorithms)
    }
    fn verify_tls13_signature(
        &self,
        m: &[u8],
        c: &rustls::pki_types::CertificateDer<'_>,
        d: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(m, c, d, &self.0.signature_verification_algorithms)
    }
    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        self.0.signature_verification_algorithms.supported_schemes()
    }
}

// ------------------------------------------------------------------------------ SFTP

pub(crate) struct HostKeyCheck {
    expected: Option<String>,
    seen: Arc<std::sync::Mutex<Option<String>>>,
}

impl russh::client::Handler for HostKeyCheck {
    type Error = anyhow::Error;

    async fn check_server_key(&mut self, key: &russh::keys::PublicKeyOrCertificate) -> Result<bool, Self::Error> {
        let fp = key.public_key().fingerprint(russh::keys::HashAlg::Sha256).to_string();
        *self.seen.lock().map_err(|_| anyhow!("lock"))? = Some(fp.clone());
        let known = match &self.expected {
            None => "not seen before, it will be remembered",
            Some(e) if e.trim() == fp => "known",
            Some(_) => "NOT the one remembered",
        };
        // Public, but the remembered one is kept with the secrets: without its colon it is
        // not blanked out.
        log::debug!("sftp: host key {} {} ({known})", key.public_key().algorithm(), fp.replace(':', " "));
        match &self.expected {
            Some(e) if e.trim() != fp => {
                bail!("SFTP host key changed! Expected {e}, server sent {fp}. If this is expected, clear the pinned fingerprint in the FTP settings.")
            }
            _ => Ok(true),
        }
    }

    async fn kex_done(&mut self, _shared_secret: Option<&[u8]>, names: &russh::Names, _session: &mut russh::client::Session) -> Result<(), Self::Error> {
        log::debug!("sftp: key exchange {}, cipher {}", names.kex.as_ref(), names.cipher.as_ref());
        Ok(())
    }

    async fn auth_banner(&mut self, banner: &str, _session: &mut russh::client::Session) -> Result<(), Self::Error> {
        log::debug!("sftp: server message: {}", snippet(banner));
        Ok(())
    }
}

/// An authenticated SFTP session (call from inside a tokio runtime).
pub(crate) struct SftpConn {
    pub session: russh::client::Handle<HostKeyCheck>,
    pub sftp: russh_sftp::client::SftpSession,
}

impl SftpConn {
    pub(crate) async fn close(self) {
        if let Err(e) = self.sftp.close().await {
            log::debug!("sftp: closing the session failed: {e}");
        }
        match self.session.disconnect(russh::Disconnect::ByApplication, "", "en").await {
            Ok(()) => log::debug!("sftp: disconnected"),
            Err(e) => log::debug!("sftp: disconnecting failed: {e}"),
        }
    }
}

/// Pinned host key (option wins over the TOFU secret).
pub(crate) fn pinned_host_key(ctx: &UploadContext) -> Option<String> {
    Some(ctx.opt("host_key")).filter(|s| !s.trim().is_empty()).or_else(|| ctx.secret("ftp", "host_key").map(str::to_string))
}

/// Connect, verify/pin the host key, authenticate and open the SFTP subsystem.
/// `seen` receives the server's fingerprint.
pub(crate) async fn sftp_connect(
    ctx: &UploadContext<'_>,
    host: &str,
    port: u16,
    user: &str,
    seen: Arc<std::sync::Mutex<Option<String>>>,
) -> Result<SftpConn> {
    crate::http::guard_test_host(host)?;
    let handler = HostKeyCheck { expected: pinned_host_key(ctx), seen };
    let password = ctx.secret("ftp", "password").map(str::to_string);
    let key_path = ctx.opt("key_path");
    let passphrase = ctx.secret("ftp", "key_passphrase").map(str::to_string);
    let config = Arc::new(russh::client::Config { inactivity_timeout: Some(Duration::from_secs(60)), ..Default::default() });
    let start = Instant::now();
    log::debug!("sftp: connecting to {host}:{port}");
    let mut session = tokio::time::timeout(Duration::from_secs(20), russh::client::connect(config, (host, port), handler))
        .await
        .map_err(|_| anyhow!("SFTP connect timed out"))?
        .inspect_err(|e| {
            let io = e.chain().find_map(|c| c.downcast_ref::<std::io::Error>().or_else(|| match c.downcast_ref::<russh::Error>() {
                Some(russh::Error::IO(io)) => Some(io),
                _ => None,
            }));
            log::debug!("sftp: {host}:{port} failed after {} ms, {}", start.elapsed().as_millis(), io.map_or("SSH problem", io_problem));
        })?;
    log::debug!("sftp: {host}:{port} connected in {} ms", start.elapsed().as_millis());
    let auth = if !key_path.trim().is_empty() {
        let path = captare_core::fsutil::expand_home(key_path.trim());
        log::debug!("sftp: signing in as {user} with the key {} ({} passphrase)", path.display(), if passphrase.is_some() { "with a" } else { "without a" });
        let key = russh::keys::load_secret_key(&path, passphrase.as_deref()).map_err(|e| anyhow!("cannot load SSH key {}: {e}", path.display()))?;
        let hash = session.best_supported_rsa_hash().await?.flatten();
        log::debug!("sftp: the key is {}, RSA hash {hash:?}", key.algorithm());
        session.authenticate_publickey(user, russh::keys::PrivateKeyWithHashAlg::new(Arc::new(key), hash)).await?
    } else {
        log::debug!("sftp: signing in as {user} {} password", if password.is_some() { "with the" } else { "without a" });
        session.authenticate_password(user, password.unwrap_or_default()).await?
    };
    if let russh::client::AuthResult::Failure { remaining_methods, partial_success } = &auth {
        log::debug!("sftp: sign-in refused, the server offers {remaining_methods:?}{}", if *partial_success { " as a second step" } else { "" });
    }
    if !auth.success() {
        bail!("SFTP authentication failed for user {user:?}");
    }
    let channel = session.channel_open_session().await?;
    channel.request_subsystem(true, "sftp").await?;
    let sftp = russh_sftp::client::SftpSession::new(channel.into_stream()).await?;
    log::debug!("sftp: signed in, file transfer ready after {} ms", start.elapsed().as_millis());
    Ok(SftpConn { session, sftp })
}

/// `what`, unless the server says nothing for as long as an upload may stall.
async fn limited<T>(ctx: &UploadContext<'_>, what: &str, f: impl Future<Output = T>) -> Result<T> {
    tokio::time::timeout(crate::http::stall_timeout(ctx.settings), f).await.map_err(|_| anyhow!("SFTP: the server stopped answering ({what})"))
}

/// Write `data` into the new file `f` at `path` and check its size there.
async fn sftp_write(ctx: &UploadContext<'_>, sftp: &russh_sftp::client::SftpSession, mut f: russh_sftp::client::fs::File, path: &str, total: u64, data: &UploadData) -> Result<()> {
    use tokio::io::AsyncWriteExt;
    let start = Instant::now();
    log::debug!("sftp: storing {path} ({total} bytes)");
    let mut reader = data.reader()?;
    let mut buf = vec![0u8; 64 * 1024];
    let mut sent = 0u64;
    loop {
        ctx.check_cancel()?;
        let n = reader.read(&mut buf)?;
        if n == 0 {
            break;
        }
        limited(ctx, "writing", f.write_all(&buf[..n])).await?.inspect_err(|e| log::debug!("sftp: transfer stopped after {sent} of {total} bytes: {e}"))?;
        sent += n as u64;
        (ctx.progress)(sent, total);
    }
    limited(ctx, "writing", f.flush()).await??;
    // Onto the server's disk, where it can do that.
    if let Err(e) = limited(ctx, "writing to its disk", f.sync_all()).await? {
        log::debug!("sftp: the server can't write the file through to its disk: {e}");
    }
    limited(ctx, "closing the file", f.shutdown()).await??;
    let stored = limited(ctx, "reading the size", sftp.metadata(path)).await?;
    let stored = stored.inspect_err(|e| log::debug!("sftp: the server doesn't tell the size: {e}")).ok().and_then(|m| m.size);
    super::check_stored("The SFTP server", Some(sent), stored)?;
    log::debug!("sftp: {sent} bytes stored in {} ms", start.elapsed().as_millis());
    Ok(())
}

/// Give the finished upload `from` its name. `false`: the server can't do that; what was
/// there is still there.
async fn sftp_into_place(ctx: &UploadContext<'_>, sftp: &russh_sftp::client::SftpSession, from: &str, to: &str, old: &str) -> Result<bool> {
    use russh_sftp::client::error::Error::Status;
    // In one step, replacing a file of that name.
    match limited(ctx, "renaming", sftp.posix_rename(from, to)).await? {
        Ok(true) => return Ok(true),
        Ok(false) | Err(Status(_)) => {}
        Err(e) => return Err(e.into()),
    }
    let rename = async |a: &str, b: &str| -> Result<bool> {
        match limited(ctx, "renaming", sftp.rename(a, b)).await? {
            Ok(()) => Ok(true),
            Err(Status(s)) => {
                log::debug!("sftp: renaming {a} to {b} refused: {}", s.error_message);
                Ok(false)
            }
            Err(e) => Err(e.into()),
        }
    };
    if rename(from, to).await? {
        return Ok(true);
    }
    // A file of that name is in the way; it goes only once the new one is there.
    if !rename(to, old).await? {
        return Ok(false);
    }
    if rename(from, to).await? {
        if let Err(e) = limited(ctx, "removing the older file", sftp.remove_file(old)).await? {
            log::debug!("sftp: {old} stays: {e}");
        }
        return Ok(true);
    }
    if !rename(old, to).await? {
        bail!("the SFTP server renamed {to} to {old} but not back");
    }
    Ok(false)
}

/// Upload over SFTP. Returns the server fingerprint when it was not pinned yet.
fn sftp_upload(ctx: &UploadContext, host: &str, port: u16, user: &str, segs: &[String], file: &str, data: &UploadData) -> Result<Option<String>> {
    let pinned = pinned_host_key(ctx);
    let seen = Arc::new(std::sync::Mutex::new(None));
    let total = data.len().unwrap_or(0);
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    let seen2 = seen.clone();
    rt.block_on(async move {
        let conn = sftp_connect(ctx, host, port, user, seen2).await?;
        let sftp = &conn.sftp;
        let mut dir = String::from(if is_absolute(ctx.options) { "" } else { "." });
        for s in segs {
            dir = format!("{dir}/{s}");
            let exists = sftp.try_exists(&dir).await.unwrap_or_else(|e| {
                log::debug!("sftp: cannot tell whether {dir} exists, creating it: {e}");
                false
            });
            if !exists {
                sftp.create_dir(&dir).await.map_err(|e| anyhow!("cannot create remote folder {dir}: {e}"))?;
                log::debug!("sftp: created folder {dir}");
            }
        }
        let target = format!("{dir}/{file}");
        let server = format!("sftp {host}:{port}");
        let unfinished = Unfinished::name(&format!("{server}/{dir}"), file);
        let mut done = false;
        if !transfer::stores_directly(&server) {
            let part = format!("{dir}/{}", unfinished.name);
            match limited(ctx, "creating the file", sftp.create(&part)).await? {
                Ok(f) => {
                    let sent = sftp_write(ctx, sftp, f, &part, total, data).await;
                    let placed = if sent.is_ok() { sftp_into_place(ctx, sftp, &part, &target, &format!("{dir}/.{file}.old")).await } else { Ok(false) };
                    done = matches!(placed, Ok(true));
                    if !done && let Ok(Err(e)) = limited(ctx, "removing the unfinished file", sftp.remove_file(&part)).await {
                        log::debug!("sftp: {part} stays: {e}");
                    }
                    sent?;
                    placed?;
                }
                Err(e) => log::debug!("sftp: cannot create {part}: {e}"),
            }
            if !done {
                transfer::store_directly(&server);
            }
        }
        if !done {
            let f = limited(ctx, "creating the file", sftp.create(&target)).await?.map_err(|e| anyhow!("cannot create {target}: {e}"))?;
            sftp_write(ctx, sftp, f, &target, total, data).await?;
        }
        conn.close().await;
        Ok::<(), anyhow::Error>(())
    })?;
    let fp = seen.lock().map_err(|_| anyhow!("lock"))?.clone();
    Ok(if pinned.is_none() { fp } else { None })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicBool;

    #[test]
    fn url_building() {
        let segs = vec!["2026-11".to_string()];
        assert_eq!(public_url("", "example.com", "https", &segs, "a b.png", true, false), "https://example.com/2026-11/a%20b.png");
        assert_eq!(public_url("https://cdn.%host/i", "example.com", "https", &segs, "x.png", true, true), "https://cdn.example.com/i/2026-11/x");
        assert_eq!(public_url("img.example.com", "h", "https", &segs, "x.png", false, false), "https://img.example.com/x.png");
    }

    #[test]
    fn protocols_and_segments() {
        assert_eq!(Protocol::parse("").unwrap(), Protocol::Sftp, "unset must not fall back to cleartext FTP");
        assert_eq!(Protocol::parse("FTPS (implicit)").unwrap().default_port(), 990);
        assert_eq!(Protocol::parse("SFTP").unwrap(), Protocol::Sftp);
        assert!(Protocol::parse("gopher").is_err());
        assert_eq!(remote_segments("a/../%host/./b", "srv"), vec!["a", "srv", "b"]);
    }

    /// Cancelling must abort the FTP copy loop (`std::io::copy` retries `Interrupted`,
    /// which used to spin forever).
    #[test]
    fn cancel_stops_the_copy_loop() {
        let env = crate::mock::Env::new();
        env.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        let ctx = env.ctx();
        let mut r = Progress { inner: std::io::Cursor::new(vec![0u8; 1024]), sent: 0, total: 1024, ctx: &ctx };
        let e = std::io::copy(&mut r, &mut std::io::sink()).unwrap_err();
        assert!(e.to_string().contains("cancelled"));
    }

    /// Real SFTP against a throwaway local `sshd` (see the report); run with
    /// `CAPTARE_SFTP_TEST=<port>:<private key>:<passphrase>:<start dir> cargo test -- --ignored sftp`.
    #[test]
    #[ignore]
    fn sftp_against_local_sshd() {
        let spec = std::env::var("CAPTARE_SFTP_TEST").expect("CAPTARE_SFTP_TEST");
        let v: Vec<&str> = spec.splitn(4, ':').collect();
        let mut env = crate::mock::Env::new();
        for (k, val) in [("protocol", "SFTP"), ("host", "127.0.0.1"), ("subfolder", "a/%host"), ("http_home", "https://i.example"), ("key_path", v[1])] {
            env.options.insert(k.into(), val.into());
        }
        env.options.insert("port".into(), toml::Value::Integer(v[0].parse().unwrap()));
        env.options.insert("username".into(), std::env::var("USER").unwrap().into());
        env.secrets.set("ftp.key_passphrase", v[2]);
        let data = UploadData::Bytes { data: Arc::new(b"SFTP DATA".to_vec()), name: "s.png".into(), mime: "image/png".into() };
        let r = Ftp.upload(&env.ctx(), &data).unwrap();
        assert_eq!(r.url.as_deref(), Some("https://i.example/a/127.0.0.1/s.png"));
        let pinned = r.updated_secrets.iter().find(|(k, _)| k == "ftp.host_key").map(|(_, v)| v.clone()).expect("host key pinned on first use");
        assert!(pinned.starts_with("SHA256:"));
        assert_eq!(std::fs::read(std::path::Path::new(v[3]).join("a/127.0.0.1/s.png")).unwrap(), b"SFTP DATA");
        // Pinned key accepted; a different pinned key is refused.
        env.secrets.set("ftp.host_key", pinned);
        let folder = std::path::Path::new(v[3]).join("a/127.0.0.1");
        for new in ["SECOND, LONGER DATA", "3rd"] {
            let data = UploadData::Text { text: new.into(), name: "s.png".into() };
            assert!(Ftp.upload(&env.ctx(), &data).unwrap().updated_secrets.is_empty());
            assert_eq!(std::fs::read_to_string(folder.join("s.png")).unwrap(), new);
            assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 1, "nothing beside it");
        }
        // Stopped halfway: the older file is untouched.
        let half = AtomicBool::new(false);
        let stop = |sent: u64, _: u64| half.store(sent > 0, std::sync::atomic::Ordering::Relaxed);
        let big = UploadData::Bytes { data: Arc::new(vec![7; 1 << 20]), name: "s.png".into(), mime: "image/png".into() };
        assert!(Ftp.upload(&UploadContext { progress: &stop, cancel: &half, ..env.ctx() }, &big).is_err());
        if !transfer::stores_directly(&format!("sftp 127.0.0.1:{}", v[0])) {
            assert_eq!(std::fs::read_to_string(folder.join("s.png")).unwrap(), "3rd");
            assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 1, "nothing beside it");
        }
        env.secrets.set("ftp.host_key", "SHA256:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA");
        let e = format!("{:#}", Ftp.upload(&env.ctx(), &data).unwrap_err());
        assert!(e.contains("host key changed"), "{e}");
    }

    type Session = (Vec<String>, Vec<u8>);

    /// What [`mock_ftp_with`] does differently from a usual server.
    #[derive(Default, Clone)]
    struct Odd {
        /// The size it says files have.
        size: Option<usize>,
        /// No renaming at all.
        no_rename: bool,
        /// Refuses to rename onto a file that is there.
        no_replace: bool,
        /// Refuses names that start with a dot.
        no_dots: bool,
        /// The connections break after this many bytes of the file.
        hang_up: Option<u64>,
        /// Files that are there already.
        files: std::collections::BTreeMap<String, Vec<u8>>,
    }

    /// Minimal in-process FTP server for one session; sends the commands and the last
    /// stored bytes.
    fn mock_ftp() -> (u16, std::sync::mpsc::Receiver<Session>) {
        let (port, rx) = mock_ftp_with(Odd::default());
        let (tx, out) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            if let Ok((log, files)) = rx.recv() {
                let _ = tx.send((log, files.into_values().next_back().unwrap_or_default()));
            }
        });
        (port, out)
    }

    type Files = std::collections::BTreeMap<String, Vec<u8>>;

    fn mock_ftp_with(odd: Odd) -> (u16, std::sync::mpsc::Receiver<(Vec<String>, Files)>) {
        use std::io::{BufRead, BufReader, Write};
        use std::net::TcpListener;
        let ctrl = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = ctrl.local_addr().unwrap().port();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let (s, _) = ctrl.accept().unwrap();
            let mut w = s.try_clone().unwrap();
            let mut r = BufReader::new(s);
            let mut log = Vec::new();
            let mut files = odd.files.clone();
            let mut from = String::new();
            let mut data = None;
            w.write_all(b"220 mock\r\n").unwrap();
            loop {
                let mut line = String::new();
                if r.read_line(&mut line).unwrap_or(0) == 0 {
                    break;
                }
                let cmd = line.trim_end().to_string();
                log.push(cmd.clone());
                let (verb, arg) = cmd.split_once(' ').unwrap_or((&cmd, ""));
                let arg = arg.to_string();
                let reply = match verb.to_ascii_uppercase().as_str() {
                    "USER" => "331 pw\r\n".to_string(),
                    "PASS" => "230 ok\r\n".to_string(),
                    "TYPE" => "200 ok\r\n".to_string(),
                    "SIZE" => match (odd.size, files.get(&arg)) {
                        (Some(n), _) => format!("213 {n}\r\n"),
                        (None, Some(f)) => format!("213 {}\r\n", f.len()),
                        _ => "550 no such file\r\n".to_string(),
                    },
                    "MKD" => "257 made\r\n".to_string(),
                    "CWD" => "250 ok\r\n".to_string(),
                    "EPSV" => {
                        let l = TcpListener::bind("127.0.0.1:0").unwrap();
                        let port = l.local_addr().unwrap().port();
                        data = Some(l);
                        format!("229 Entering Extended Passive Mode (|||{port}|)\r\n")
                    }
                    "STOR" if odd.no_dots && arg.starts_with('.') => "553 name not allowed\r\n".to_string(),
                    "STOR" => {
                        w.write_all(b"150 go\r\n").unwrap();
                        let (d, _) = data.take().unwrap().accept().unwrap();
                        let mut got = Vec::new();
                        let _ = std::io::Read::read_to_end(&mut std::io::Read::take(d, odd.hang_up.unwrap_or(u64::MAX)), &mut got);
                        files.insert(arg, got);
                        if odd.hang_up.is_some() {
                            break;
                        }
                        "226 done\r\n".to_string()
                    }
                    "RNFR" if odd.no_rename => "502 no\r\n".to_string(),
                    "RNFR" if !files.contains_key(&arg) => "550 no such file\r\n".to_string(),
                    "RNFR" => {
                        from = arg;
                        "350 to what\r\n".to_string()
                    }
                    "RNTO" if odd.no_replace && files.contains_key(&arg) => "550 exists\r\n".to_string(),
                    "RNTO" => {
                        let f = files.remove(&from).unwrap();
                        files.insert(arg, f);
                        "250 ok\r\n".to_string()
                    }
                    "DELE" => if files.remove(&arg).is_some() { "250 ok\r\n" } else { "550 no such file\r\n" }.to_string(),
                    "QUIT" => {
                        w.write_all(b"221 bye\r\n").unwrap();
                        break;
                    }
                    _ => "502 no\r\n".to_string(),
                };
                w.write_all(reply.as_bytes()).unwrap();
            }
            let _ = tx.send((log, files));
        });
        (port, rx)
    }

    /// What was there is replaced only by a whole file, on every kind of server.
    #[test]
    fn an_upload_takes_its_place_only_when_whole() {
        let old = Files::from([("a.txt".to_string(), b"old".to_vec())]);
        let data = UploadData::Text { text: "new text".into(), name: "a.txt".into() };
        let up = |odd: Odd| {
            let (port, rx) = mock_ftp_with(odd);
            let r = Ftp.upload(&ftp_env(port, "x").ctx(), &data);
            let (log, files) = rx.recv().unwrap();
            (r, log, files)
        };
        let new = Files::from([("a.txt".to_string(), b"new text".to_vec())]);
        for odd in [Odd::default(), Odd { no_replace: true, ..Default::default() }, Odd { no_rename: true, ..Default::default() }, Odd { no_dots: true, ..Default::default() }] {
            for files in [old.clone(), Files::new()] {
                let (r, log, files) = up(Odd { files, ..odd.clone() });
                r.unwrap();
                assert_eq!(files, new, "{log:?}");
            }
        }
        // Cut short, or the connection lost: the older file is untouched.
        for odd in [Odd { size: Some(3), ..Default::default() }, Odd { hang_up: Some(2), ..Default::default() }] {
            let (r, log, files) = up(Odd { files: old.clone(), ..odd });
            assert!(crate::is_retryable(&r.unwrap_err()));
            assert_eq!(files["a.txt"], b"old", "{log:?}");
        }
    }

    fn ftp_env(port: u16, subfolder: &str) -> crate::mock::Env {
        let mut env = crate::mock::Env::new();
        for (k, v) in [("protocol", "FTP"), ("host", "127.0.0.1"), ("username", "bob"), ("subfolder", subfolder), ("http_home", "https://i.example")] {
            env.options.insert(k.into(), v.into());
        }
        env.options.insert("port".into(), (port as i64).into());
        env.secrets.set("ftp.password", "pw");
        env
    }

    #[test]
    fn absolute_subfolder_starts_at_the_root() {
        let (port, rx) = mock_ftp();
        let mut env = ftp_env(port, "/srv/img");
        env.options.insert("http_home_add_subfolder".into(), false.into());
        let data = UploadData::Text { text: "x".into(), name: "a.txt".into() };
        assert_eq!(Ftp.upload(&env.ctx(), &data).unwrap().url.as_deref(), Some("https://i.example/a.txt"));
        let cwd: Vec<String> = rx.recv().unwrap().0.into_iter().filter(|l| l.starts_with("CWD")).collect();
        assert_eq!(cwd, ["CWD /", "CWD srv", "CWD img"]);
    }

    /// A file the server cut short isn't uploaded, whatever it answered to the transfer.
    #[test]
    fn a_cut_off_copy_is_an_error() {
        let data = UploadData::Text { text: "12345".into(), name: "a.txt".into() };
        let up = |size| Ftp.upload(&ftp_env(mock_ftp_with(Odd { size, ..Default::default() }).0, "x").ctx(), &data);
        assert!(up(None).is_ok());
        let e = up(Some(3)).unwrap_err();
        assert!(format!("{e:#}").contains("3 of 5 bytes") && crate::is_retryable(&e), "{e:#}");
    }

    /// A server that accepts and then says nothing (a wrong port) must not block forever.
    #[test]
    fn silent_server_times_out() {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let mut env = ftp_env(l.local_addr().unwrap().port(), "x");
        env.settings.timeout_secs = 5;
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(Ftp.upload(&env.ctx(), &UploadData::Text { text: "x".into(), name: "a.txt".into() }).is_err());
        });
        assert_eq!(rx.recv_timeout(Duration::from_secs(30)), Ok(true));
    }

    /// An active-mode server for one session: connects back for each transfer command and
    /// sends `listing`, or with `None` nothing, holding the connection open.
    fn active_ftp(listing: Option<&'static str>) -> u16 {
        use std::io::{BufRead, BufReader, Write};
        let ctrl = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = ctrl.local_addr().unwrap().port();
        std::thread::spawn(move || {
            let (s, _) = ctrl.accept().unwrap();
            let mut w = s.try_clone().unwrap();
            let (mut back, mut held) = (0u16, Vec::new());
            w.write_all(b"220 mock\r\n").unwrap();
            for line in BufReader::new(s).lines().map_while(Result::ok) {
                let reply: &[u8] = match line.split(' ').next().unwrap_or("") {
                    "USER" => b"331 pw\r\n",
                    "PASS" => b"230 ok\r\n",
                    "TYPE" => b"200 ok\r\n",
                    "PORT" => {
                        let n: Vec<u16> = line[5..].split(',').map(|n| n.trim().parse().unwrap()).collect();
                        back = n[4] * 256 + n[5];
                        b"200 ok\r\n"
                    }
                    "MLSD" if listing.is_some() => b"500 what\r\n",
                    "LIST" | "MLSD" => {
                        w.write_all(b"150 go\r\n").unwrap();
                        let mut d = std::net::TcpStream::connect(("127.0.0.1", back)).unwrap();
                        match listing {
                            Some(l) => {
                                d.write_all(l.as_bytes()).unwrap();
                                drop(d);
                                b"226 done\r\n"
                            }
                            None => {
                                held.push(d);
                                continue;
                            }
                        }
                    }
                    _ => b"221 bye\r\n",
                };
                if w.write_all(reply).is_err() {
                    break;
                }
            }
        });
        port
    }

    fn list_active(port: u16) -> Result<Vec<String>> {
        let mut env = ftp_env(port, "");
        env.options.insert("active_mode".into(), true.into());
        env.settings.timeout_secs = 5;
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let r = crate::browse::list(&crate::Registry::new(vec![]), "ftp", &env.ctx(), "shots");
            let _ = tx.send(r.map(|l| l.into_iter().map(|e| e.name).collect()));
        });
        rx.recv_timeout(Duration::from_secs(40)).expect("the listing never ended")
    }

    #[test]
    fn active_mode_lists_without_mlsd() {
        let port = active_ftp(Some("-rw-rw-r-- 1 0 1 8192 Nov 5 2018 a b.png\r\ndrwxr-xr-x 2 0 1 4096 Nov 5 2018 old\r\n"));
        let mut names = list_active(port).unwrap();
        names.sort();
        assert_eq!(names, ["a b.png", "old"]);
    }

    #[test]
    fn active_mode_listing_from_a_silent_server_ends() {
        assert!(list_active(active_ftp(None)).is_err());
    }

    /// The handshake on an accepted (active mode) connection has a limit too.
    #[test]
    fn tls_with_a_silent_server_ends() {
        use suppaftp::{TlsConnector as _, TlsStream as _};
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let s = std::net::TcpStream::connect(l.local_addr().unwrap()).unwrap();
        let tls = LimitedTls { inner: suppaftp::RustlsConnector::from(tls_config(false)), stall: Duration::from_millis(300) };
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut s = tls.connect("localhost", s).unwrap();
            let _ = tx.send(s.mut_ref().read(&mut [0; 8]).is_err());
        });
        assert_eq!(rx.recv_timeout(Duration::from_secs(20)), Ok(true));
    }

    #[test]
    fn every_address_is_tried() {
        let addr = |l: &std::net::TcpListener| l.local_addr().unwrap();
        let closed = addr(&std::net::TcpListener::bind("127.0.0.1:0").unwrap());
        let open = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        assert_eq!(connect_any(&[closed, addr(&open)]).unwrap().peer_addr().unwrap(), addr(&open));
        assert!(connect_any(&[closed]).is_err());
        assert!(connect_any(&[]).is_err());
    }

    #[test]
    fn plain_ftp_upload_against_mock() {
        let (port, rx) = mock_ftp();
        let env = ftp_env(port, "shots");
        let data = UploadData::Bytes { data: Arc::new(b"HELLO FTP".to_vec()), name: "a.png".into(), mime: "image/png".into() };
        let r = Ftp.upload(&env.ctx(), &data).unwrap();
        assert_eq!(r.url.as_deref(), Some("https://i.example/shots/a.png"));
        let (log, stored) = rx.recv().unwrap();
        assert_eq!(stored, b"HELLO FTP");
        assert!(log.iter().any(|l| l == "USER bob"));
        assert!(log.iter().any(|l| l == "MKD shots") && log.iter().any(|l| l == "CWD shots"));
        assert!(log.iter().any(|l| l == "STOR .a.png.part") && log.iter().any(|l| l == "RNTO a.png"), "{log:?}");
    }
}
