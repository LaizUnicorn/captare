//! Local or shared folders (shared_folder, localhost).

use super::*;

pub(super) fn local_root(ctx: &UploadContext) -> Result<PathBuf> {
    let dir = captare_core::fsutil::expand_home(&ctx.opt("directory"));
    if !dir.is_dir() {
        bail!("directory {} does not exist (is the share mounted?)", dir.display());
    }
    dir.canonicalize().with_context(|| format!("cannot open {}", dir.display()))
}

pub(super) fn local_url(ctx: &UploadContext, rel: &str) -> Option<String> {
    let url_base = ctx.opt("url_base");
    if url_base.trim().is_empty() { None } else { Some(format!("{}/{}", base(&url_base), encode_path(rel))) }
}

/// Resolve `rel` under `root`, following symlinks, and refuse anything outside it.
pub(super) fn confined(root: &Path, rel: &str) -> Result<PathBuf> {
    let mut p = root.to_path_buf();
    for s in segments(rel)? {
        p.push(s);
    }
    let real = p.canonicalize().with_context(|| format!("{rel:?} not found"))?;
    if !real.starts_with(root) {
        bail!("{rel:?} points outside the destination folder");
    }
    Ok(real)
}

pub(super) fn local_list(ctx: &UploadContext, dir: &str) -> Result<Vec<RemoteEntry>> {
    let root = local_root(ctx)?;
    let d = confined(&root, dir)?;
    let mut out = Vec::new();
    for e in std::fs::read_dir(&d).with_context(|| format!("cannot read {}", d.display()))? {
        let e = match e {
            Ok(e) => e,
            Err(e) => {
                log::debug!("{}: an entry cannot be read: {e}", d.display());
                continue;
            }
        };
        let name = e.file_name().to_string_lossy().into_owned();
        if name.ends_with(".part") && name.starts_with('.') {
            continue;
        }
        let Ok(lmeta) = e.path().symlink_metadata().inspect_err(|err| log::debug!("{} left out: {err}", e.path().display())) else { continue };
        let meta = if lmeta.file_type().is_symlink() {
            // Only show links that stay inside the root.
            match e.path().canonicalize() {
                Ok(real) if real.starts_with(&root) => match real.metadata() {
                    Ok(m) => m,
                    Err(err) => {
                        log::debug!("{} left out: {err}", e.path().display());
                        continue;
                    }
                },
                _ => {
                    log::debug!("{} left out: a link to nothing or to outside the folder", e.path().display());
                    continue;
                }
            }
        } else {
            lmeta
        };
        let path = join(dir, &name);
        let is_dir = meta.is_dir();
        out.push(RemoteEntry {
            public_url: if is_dir { None } else { local_url(ctx, &path) },
            name,
            path,
            is_dir,
            size: if is_dir { None } else { Some(meta.len()) },
            modified: meta.modified().ok().and_then(from_system),
        });
    }
    Ok(out)
}

pub(super) fn local_delete(ctx: &UploadContext, path: &str) -> Result<()> {
    let root = local_root(ctx)?;
    let parent_dir = confined(&root, &parent(path))?;
    let target = parent_dir.join(file_name_of(path));
    let meta = target.symlink_metadata().with_context(|| format!("{path:?} not found"))?;
    if meta.is_dir() {
        bail!("folders cannot be deleted from the browser");
    }
    // Removes a symlink itself, never its target.
    std::fs::remove_file(&target).with_context(|| format!("cannot delete {}", target.display()))
}

pub(super) fn local_download(ctx: &UploadContext, path: &str, dest: &Path) -> Result<()> {
    let root = local_root(ctx)?;
    let src = confined(&root, path)?;
    let meta = src.metadata()?;
    if !meta.is_file() {
        bail!("{path:?} is not a file");
    }
    let max = max_download(dest);
    if meta.len() > max {
        return Err(crate::http::no_room(meta.len(), max));
    }
    let f = std::fs::File::open(&src).with_context(|| format!("cannot open {}", src.display()))?;
    copy_capped(f, dest, max, meta.len(), ctx.progress, ctx.cancel)?;
    Ok(())
}
