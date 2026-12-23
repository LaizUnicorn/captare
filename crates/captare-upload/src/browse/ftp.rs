//! FTP, FTPS and SFTP.

use std::io::Read;

use suppaftp::{FtpError, FtpResult, RustlsFtpStream, Status};

use super::*;
use crate::builtin::ftp::{ftp_connect, ftp_quit, is_absolute, limit_stalls, log_data_tls, log_ftp_error, public_url, sftp_connect, Protocol, Target};

fn url_for(ctx: &UploadContext, host: &str, path: &str) -> String {
    let segs: Vec<String> = segments(&parent(path)).unwrap_or_default();
    public_url(
        &ctx.opt("http_home"),
        host,
        &ctx.opt_or("browser_protocol", "https"),
        &segs,
        &file_name_of(path),
        ctx.opt_bool("http_home_add_subfolder", true),
        ctx.opt_bool("http_no_extension", false),
    )
}

/// `path` of the browser on the server: below `/` when the sub-folder setting is absolute
/// (so the folder uploads go to is found), else below the login folder.
fn sftp_path(ctx: &UploadContext, path: &str) -> String {
    if is_absolute(ctx.options) {
        format!("/{path}")
    } else if path.is_empty() {
        ".".into()
    } else {
        format!("./{path}")
    }
}

fn ftp_path(ctx: &UploadContext, path: &str) -> String {
    if is_absolute(ctx.options) { format!("/{path}") } else { path.to_string() }
}

/// Run `f` on an SFTP session; persists a newly seen host key (TOFU).
fn with_sftp<R>(
    ctx: &UploadContext,
    t: &Target,
    f: impl for<'a> AsyncFnOnce(&'a russh_sftp::client::SftpSession) -> Result<R>,
) -> Result<R> {
    let pinned = crate::builtin::ftp::pinned_host_key(ctx);
    let seen = Arc::new(Mutex::new(None));
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    let r = rt.block_on(async {
        let conn = sftp_connect(ctx, &t.host, t.port, &t.user, seen.clone()).await?;
        let r = f(&conn.sftp).await;
        conn.close().await;
        r
    });
    if let (None, Some(fp)) = (&pinned, seen.lock().ok().and_then(|g| g.clone())) {
        remember(vec![("ftp.host_key".into(), fp)]);
    }
    r
}

/// The lines of a folder listing. (Not the library's own `mlsd` and `list`: in active mode
/// they wait forever on a server that opens the connection and then says nothing.)
fn list_lines(ftp: &mut RustlsFtpStream, command: &str, target: Option<&str>, ctx: &UploadContext) -> FtpResult<Vec<String>> {
    let command = target.map(|t| format!("{command} {t}")).unwrap_or_else(|| command.to_string());
    let (_, mut data) = ftp.custom_data_command(command, &[Status::AboutToSend, Status::AlreadyOpen])?;
    limit_stalls(data.get_ref().get_ref(), ctx).map_err(FtpError::ConnectionError)?;
    let lines = RustlsFtpStream::get_lines_from_stream(&mut std::io::BufReader::new(&mut data));
    log_data_tls(data.get_mut());
    let end = data.finish();
    let lines = lines?;
    end?;
    Ok(lines)
}

pub(super) fn list(ctx: &UploadContext, dir: &str) -> Result<Vec<RemoteEntry>> {
    let t = Target::from_ctx(ctx)?;
    if t.proto == Protocol::Sftp {
        let host = t.host.clone();
        return with_sftp(ctx, &t, async |sftp| {
            let mut out = Vec::new();
            let rd = sftp.read_dir(sftp_path(ctx, dir)).await.map_err(|e| anyhow!("cannot list {dir:?}: {e}"))?;
            for e in rd {
                let name = e.file_name().to_string();
                if name == "." || name == ".." {
                    continue;
                }
                let path = join(dir, &name);
                let mut meta = e.metadata();
                if meta.is_symlink() {
                    match sftp.metadata(sftp_path(ctx, &path)).await {
                        Ok(m) => meta = m,
                        Err(e) => {
                            log::debug!("sftp: link {path} left out, its target cannot be read: {e}");
                            continue;
                        }
                    }
                }
                let is_dir = meta.is_dir();
                out.push(RemoteEntry {
                    public_url: if is_dir { None } else { Some(url_for(ctx, &host, &path)) },
                    name,
                    path,
                    is_dir,
                    size: if is_dir { None } else { meta.size },
                    modified: meta.mtime.and_then(|m| Utc.timestamp_opt(m as i64, 0).single()),
                });
            }
            Ok(out)
        });
    }
    let mut ftp = ftp_connect(ctx, t.proto, &t.host, t.port, &t.user)?;
    let target = ftp_path(ctx, dir);
    let target = Some(target.as_str()).filter(|t| !t.is_empty());
    let (lines, mlsd) = match list_lines(&mut ftp, "MLSD", target, ctx) {
        // Servers without MLSD.
        Err(e @ FtpError::UnexpectedResponse(_)) => {
            log_ftp_error("MLSD", &e);
            log::debug!("ftp: listing with LIST instead");
            (list_lines(&mut ftp, "LIST", target, ctx), false)
        }
        r => (r, true),
    };
    let lines = lines.inspect_err(|e| log_ftp_error("listing", e)).map_err(|e| anyhow!("cannot list {dir:?}: {e}"))?;
    ftp_quit(&mut ftp);
    let total = lines.len();
    let mut unread = 0;
    let mut out = Vec::new();
    for line in lines {
        let parsed = if mlsd { suppaftp::list::ListParser::parse_mlsd(&line) } else { suppaftp::list::File::try_from(line.as_str()) };
        let Ok(f) = parsed else {
            unread += 1;
            continue;
        };
        let name = f.name().to_string();
        if name == "." || name == ".." || name.is_empty() || name.contains('/') {
            continue;
        }
        let path = join(dir, &name);
        let is_dir = f.is_directory();
        out.push(RemoteEntry {
            public_url: if is_dir { None } else { Some(url_for(ctx, &t.host, &path)) },
            name,
            path,
            is_dir,
            size: if is_dir { None } else { Some(f.size() as u64) },
            modified: from_system(f.modified()),
        });
    }
    if unread > 0 {
        // "total 12" is normal with LIST.
        log::debug!("ftp: {unread} of {total} lines of the listing are not understood");
    }
    Ok(out)
}

pub(super) fn delete(ctx: &UploadContext, path: &str) -> Result<()> {
    let t = Target::from_ctx(ctx)?;
    if t.proto == Protocol::Sftp {
        return with_sftp(ctx, &t, async |sftp| {
            let m = sftp.symlink_metadata(sftp_path(ctx, path)).await.map_err(|e| anyhow!("{path:?}: {e}"))?;
            if m.is_dir() {
                bail!("folders cannot be deleted from the browser");
            }
            sftp.remove_file(sftp_path(ctx, path)).await.map_err(|e| anyhow!("cannot delete {path:?}: {e}"))
        });
    }
    let mut ftp = ftp_connect(ctx, t.proto, &t.host, t.port, &t.user)?;
    let r = ftp.rm(ftp_path(ctx, path)).inspect_err(|e| log_ftp_error("DELE", e)).map_err(|e| anyhow!("cannot delete {path:?}: {e}"));
    ftp_quit(&mut ftp);
    r
}

pub(super) fn download(ctx: &UploadContext, path: &str, dest: &Path) -> Result<()> {
    let t = Target::from_ctx(ctx)?;
    if t.proto == Protocol::Sftp {
        return with_sftp(ctx, &t, async |sftp| {
            use tokio::io::AsyncReadExt;
            let meta = sftp.metadata(sftp_path(ctx, path)).await.inspect_err(|e| log::debug!("sftp: size of {path} unknown: {e}"));
            let total = meta.ok().and_then(|m| m.size).unwrap_or(0);
            let max = max_download(dest);
            if total > max {
                return Err(crate::http::no_room(total, max));
            }
            let mut f = sftp.open(sftp_path(ctx, path)).await.map_err(|e| anyhow!("cannot open {path:?}: {e}"))?;
            let mut part = PartFile::create(dest, max)?;
            let mut buf = vec![0u8; 64 * 1024];
            loop {
                ctx.check_cancel()?;
                let n = f.read(&mut buf).await?;
                if n == 0 {
                    break;
                }
                part.write(&buf[..n])?;
                (ctx.progress)(part.written, total.max(part.written));
            }
            part.complete(total)?;
            part.commit()
        });
    }
    let mut ftp = ftp_connect(ctx, t.proto, &t.host, t.port, &t.user)?;
    let remote = ftp_path(ctx, path);
    let total = ftp.size(&remote).inspect_err(|e| log_ftp_error("SIZE", e)).map(|s| s as u64).unwrap_or(0);
    let max = max_download(dest);
    if total > max {
        return Err(crate::http::no_room(total, max));
    }
    let mut stream = ftp.retr_as_stream(&remote).inspect_err(|e| log_ftp_error("RETR", e)).map_err(|e| anyhow!("cannot download {path:?}: {e}"))?;
    limit_stalls(stream.get_ref().get_ref(), ctx)?;
    let mut part = PartFile::create(dest, max)?;
    let r = (|| -> Result<()> {
        let mut buf = vec![0u8; 64 * 1024];
        loop {
            ctx.check_cancel()?;
            let n = stream.read(&mut buf).map_err(|e| anyhow!("download failed: {e}"))?;
            if n == 0 {
                return Ok(());
            }
            part.write(&buf[..n])?;
            (ctx.progress)(part.written, total.max(part.written));
        }
    })();
    log_data_tls(stream.get_mut());
    let fin = stream.finish().inspect_err(|e| log_ftp_error("end of the transfer", e)).map_err(|e| anyhow!("FTP transfer failed: {e}"));
    ftp_quit(&mut ftp);
    r?;
    // Only now: a transfer that was cut off must not take the place of a file at `dest`.
    fin?;
    part.complete(total)?;
    part.commit()
}

/// A download written to a `.part` sibling and renamed on success.
struct PartFile {
    tmp: PathBuf,
    dest: PathBuf,
    f: Option<std::fs::File>,
    written: u64,
    /// The most there is room for.
    max: u64,
}

impl PartFile {
    fn create(dest: &Path, max: u64) -> Result<PartFile> {
        let name = dest.file_name().ok_or_else(|| anyhow!("invalid destination"))?.to_string_lossy().into_owned();
        let tmp = dest.with_file_name(format!(".{name}.part"));
        let f = captare_core::fsutil::create_private_file(&tmp).with_context(|| format!("cannot create {}", tmp.display()))?;
        Ok(PartFile { tmp, dest: dest.to_path_buf(), f: Some(f), written: 0, max })
    }
    fn write(&mut self, b: &[u8]) -> Result<()> {
        use std::io::Write;
        self.written += b.len() as u64;
        if self.written > self.max {
            return Err(crate::http::no_room(self.written, self.max));
        }
        self.f.as_mut().ok_or_else(|| anyhow!("closed"))?.write_all(b)?;
        Ok(())
    }
    /// All of the `total` bytes the server announced (0: it didn't) are here.
    fn complete(&self, total: u64) -> Result<()> {
        if self.written < total {
            bail!("the server sent only {} of {total} bytes", self.written);
        }
        Ok(())
    }
    fn commit(mut self) -> Result<()> {
        if let Some(Err(e)) = self.f.take().map(|f| f.sync_all()) {
            log::debug!("cannot flush {} to disk: {e}", self.tmp.display());
        }
        std::fs::rename(&self.tmp, &self.dest).with_context(|| format!("cannot write {}", self.dest.display()))?;
        log::debug!("sftp: {} bytes written to {}", self.written, self.dest.display());
        Ok(())
    }
}

impl Drop for PartFile {
    fn drop(&mut self) {
        if self.f.is_some() {
            log::debug!("sftp: download stopped after {} bytes", self.written);
            if let Err(e) = std::fs::remove_file(&self.tmp) {
                log::debug!("the unfinished download {} is not removed: {e}", self.tmp.display());
            }
        }
    }
}
