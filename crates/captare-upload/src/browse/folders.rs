//! Making folders and renaming, in the remote browser. Neither ever replaces anything: the
//! folder is looked at first, and the services are told to refuse a name that is taken.

use super::*;

/// Object storage has no folders: one is there as soon as a file is in it. Its files can't be
/// renamed either, only copied and deleted, which is not done here.
const REAL_FOLDERS: &[&str] = &["ftp", "webdav", "shared_folder", "localhost", "dropbox", "google_drive", "onedrive"];

/// Whether `id` stores folders, and can rename.
pub fn has_folders(id: &str) -> bool {
    REAL_FOLDERS.contains(&account_base(id).unwrap_or(id))
}

/// `name` for a file or folder on `id`, checked.
fn new_name(id: &str, name: &str) -> Result<String> {
    let name = name.trim();
    let bad = name.is_empty() || matches!(name, "." | "..") || name.contains(['/', '\\']) || name.chars().any(|c| c.is_control() || is_bidi_control(c));
    // On Windows `a:b` would be a hidden part of the file `a`.
    let local = matches!(id, "shared_folder" | "localhost") && captare_core::fsutil::sanitize_file_name(name) != name;
    if bad || local {
        bail!("{name:?} can't be used as a name");
    }
    Ok(name.to_string())
}

/// Fails when `dir` has something named `name` (other than the entry at `except`).
fn must_be_free(registry: &Registry, id: &str, ctx: &UploadContext, dir: &str, name: &str, except: &str) -> Result<()> {
    if list_from(registry, id, ctx, dir, name)?.iter().any(|e| e.path != except && e.name.to_lowercase() == name.to_lowercase()) {
        bail!("there is already something named {name:?}");
    }
    Ok(())
}

/// Make the folder `name` in `dir`; its path.
pub fn new_folder(registry: &Registry, id: &str, ctx: &UploadContext, dir: &str, name: &str) -> Result<String> {
    logged(id, "making a folder in", dir, |_| (log::Level::Info, String::new()), || new_folder_inner(registry, id, ctx, dir, name))
}

fn new_folder_inner(registry: &Registry, id: &str, ctx: &UploadContext, dir: &str, name: &str) -> Result<String> {
    if let Some(base) = account_base(id) {
        return via_account(id, base, ctx, |c| new_folder_inner(registry, base, c, dir, name));
    }
    let name = new_name(id, name)?;
    must_be_free(registry, id, ctx, dir, &name, "")?;
    if id == "google_drive" {
        return gdrive_new_folder(ctx, dir, &name);
    }
    let path = join(&clean(dir)?, &name);
    match id {
        "webdav" => {
            let r = ctx.send(Request::new(Method::from_bytes(b"MKCOL")?, format!("{}/", webdav_url(ctx, &path))).header("Authorization", webdav_auth(ctx)?))?;
            made("WebDAV", &r)?;
        }
        "shared_folder" | "localhost" => {
            let parent = confined(&local_root(ctx)?, dir)?;
            std::fs::create_dir(parent.join(&name)).with_context(|| format!("cannot make the folder {name:?}"))?;
        }
        "ftp" => ftp::new_folder(ctx, &path)?,
        "dropbox" => {
            dropbox_call(ctx, "create_folder_v2", serde_json::json!({"path": dropbox_path(&path), "autorename": false}))?;
        }
        "onedrive" => {
            let auth = bearer(ctx, "onedrive", &oauth::MICROSOFT)?;
            let url = format!("{}/children", onedrive_item(&ctx.api("https://graph.microsoft.com"), &clean(dir)?));
            let r = ctx.send(Request::post(url).header("Authorization", auth).json(&serde_json::json!({"name": name, "folder": {}, "@microsoft.graph.conflictBehavior": "fail"})))?;
            made("OneDrive", &r)?;
        }
        // Object storage: see [`REAL_FOLDERS`].
        _ => {}
    }
    Ok(path)
}

/// Give the entry at `path`, which is in the folder `dir`, the name `name`.
pub fn rename(registry: &Registry, id: &str, ctx: &UploadContext, dir: &str, path: &str, name: &str) -> Result<()> {
    logged(id, "renaming", path, |_| (log::Level::Info, String::new()), || rename_inner(registry, id, ctx, dir, path, name))
}

fn rename_inner(registry: &Registry, id: &str, ctx: &UploadContext, dir: &str, path: &str, name: &str) -> Result<()> {
    if let Some(base) = account_base(id) {
        return via_account(id, base, ctx, |c| rename_inner(registry, base, c, dir, path, name));
    }
    if !has_folders(id) {
        bail!("this service can't rename files");
    }
    let name = new_name(id, name)?;
    must_be_free(registry, id, ctx, dir, &name, path)?;
    if id == "google_drive" {
        return gdrive_rename(ctx, path, &name);
    }
    let path = clean(path)?;
    if path.is_empty() {
        bail!("nothing to rename");
    }
    let to = join(&parent(&path), &name);
    match id {
        "webdav" => {
            let r = ctx.send(
                Request::new(Method::from_bytes(b"MOVE")?, webdav_url(ctx, &path))
                    .header("Authorization", webdav_auth(ctx)?)
                    .header("Destination", webdav_url(ctx, &to))
                    .header("Overwrite", "F"),
            )?;
            // 207: some of it could not be moved.
            if r.status == 207 {
                bail!("WebDAV: not all of it was renamed: {}", snippet(&r.body));
            }
            made("WebDAV", &r)
        }
        "shared_folder" | "localhost" => {
            let folder = confined(&local_root(ctx)?, &parent(&path))?;
            let old = file_name_of(&path);
            let target = folder.join(&name);
            // The same file in another spelling (`a.png` to `A.png`) is there on Windows.
            if target.symlink_metadata().is_ok() && old.to_lowercase() != name.to_lowercase() {
                bail!("there is already something named {name:?}");
            }
            std::fs::rename(folder.join(old), target).with_context(|| format!("cannot rename {path:?}"))
        }
        "ftp" => ftp::rename(ctx, &path, &to),
        "dropbox" => dropbox_call(ctx, "move_v2", serde_json::json!({"from_path": dropbox_path(&path), "to_path": dropbox_path(&to), "autorename": false})),
        "onedrive" => {
            let auth = bearer(ctx, "onedrive", &oauth::MICROSOFT)?;
            let r = ctx.send(
                Request::new(Method::PATCH, onedrive_item(&ctx.api("https://graph.microsoft.com"), &path))
                    .header("Authorization", auth)
                    .json(&serde_json::json!({"name": name, "@microsoft.graph.conflictBehavior": "fail"})),
            )?;
            made("OneDrive", &r)
        }
        _ => bail!("this service can't rename files"),
    }
}

/// `r` is the service's yes; 405 (WebDAV), 409 and 412 mean the name is taken.
fn made(service: &str, r: &crate::http::Response) -> Result<()> {
    if r.is_success() {
        return Ok(());
    }
    bail!("{service}: refused (HTTP {}): {}", r.status, snippet(&r.body))
}

fn dropbox_call(ctx: &UploadContext, what: &str, arg: serde_json::Value) -> Result<()> {
    let auth = bearer(ctx, "dropbox", &oauth::DROPBOX)?;
    let r = ctx.send(Request::post(format!("{}/2/files/{what}", ctx.api("https://api.dropboxapi.com"))).header("Authorization", auth).json(&arg))?;
    made("Dropbox", &r)
}

fn gdrive_new_folder(ctx: &UploadContext, dir: &str, name: &str) -> Result<String> {
    let set = ctx.opt("folder_id");
    let parent = match (dir.trim(), set.trim()) {
        ("", "") => "root".to_string(),
        ("", d) | (d, _) => gdrive_id(d)?,
    };
    let auth = bearer(ctx, "google_drive", &oauth::GOOGLE_DRIVE)?;
    let url = format!("{}/drive/v3/files?fields=id&supportsAllDrives=true", ctx.api("https://www.googleapis.com"));
    let r = ctx.send(Request::post(url).header("Authorization", auth).json(&serde_json::json!({"name": name, "mimeType": FOLDER_MIME, "parents": [parent]})))?;
    made("Google Drive", &r)?;
    gdrive_id(json_str(&r.json()?, &["id"]).ok_or_else(|| anyhow!("Google Drive sent no id for the new folder"))?)
}

fn gdrive_rename(ctx: &UploadContext, id: &str, name: &str) -> Result<()> {
    let id = gdrive_id(id)?;
    if id.is_empty() {
        bail!("nothing to rename");
    }
    let auth = bearer(ctx, "google_drive", &oauth::GOOGLE_DRIVE)?;
    let url = format!("{}/drive/v3/files/{}?supportsAllDrives=true", ctx.api("https://www.googleapis.com"), pct(&id));
    let r = ctx.send(Request::new(Method::PATCH, url).header("Authorization", auth).json(&serde_json::json!({"name": name})))?;
    made("Google Drive", &r)
}

/// The setting that holds the folder uploads go to, as its key and its value for the folder
/// `dir` of the browser. `None`: the service has none, or `dir` can't be written in it.
pub fn folder_setting(id: &str, options: &toml::Table, dir: &str) -> Option<(&'static str, String)> {
    let key = folder_key(id)?;
    if key == "folder_id" && dir.is_empty() {
        return Some((key, String::new()));
    }
    Some((key, upload_options(id, options, dir)?.get(key)?.as_str()?.to_string()))
}

/// The key of that setting.
pub fn folder_key(id: &str) -> Option<&'static str> {
    match account_base(id).unwrap_or(id) {
        "google_drive" => Some("folder_id"),
        "ftp" => Some("subfolder"),
        b if BROWSABLE.contains(&b) => Some("path"),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mock::{Env, Reply, serve};

    fn reg() -> Registry {
        Registry::new(vec![])
    }

    #[test]
    fn local_folders_and_names() {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("a.png"), "a").unwrap();
        std::fs::write(root.path().join("b.png"), "b").unwrap();
        let mut env = Env::new();
        env.options.insert("directory".into(), root.path().display().to_string().into());
        let (r, id) = (reg(), "shared_folder");
        assert_eq!(new_folder(&r, id, &env.ctx(), "", "new").unwrap(), "new");
        assert_eq!(new_folder(&r, id, &env.ctx(), "new", "in it").unwrap(), "new/in it");
        assert!(root.path().join("new/in it").is_dir());
        assert!(new_folder(&r, id, &env.ctx(), "", "New").is_err());
        for bad in ["", "..", "a/b", "a\\b", "a:b"] {
            assert!(new_folder(&r, id, &env.ctx(), "", bad).is_err(), "{bad}");
            assert!(rename(&r, id, &env.ctx(), "", "a.png", bad).is_err(), "{bad}");
        }
        // Nothing is ever replaced.
        assert!(rename(&r, id, &env.ctx(), "", "a.png", "b.png").is_err());
        assert!(rename(&r, id, &env.ctx(), "", "a.png", "B.png").is_err());
        assert_eq!(std::fs::read(root.path().join("b.png")).unwrap(), b"b");
        rename(&r, id, &env.ctx(), "", "a.png", "A.png").unwrap();
        rename(&r, id, &env.ctx(), "", "A.png", "c.png").unwrap();
        assert_eq!(std::fs::read(root.path().join("c.png")).unwrap(), b"a");
        rename(&r, id, &env.ctx(), "", "new", "old").unwrap();
        assert!(root.path().join("old/in it").is_dir());
    }

    #[test]
    fn webdav_never_overwrites() {
        let listing = r#"<d:multistatus xmlns:d="DAV:"><d:response><d:href>/x/a.png</d:href></d:response><d:response><d:href>/x/b.png</d:href></d:response></d:multistatus>"#;
        let (base, rx) = serve(5, move |r| match r.method.as_str() {
            "PROPFIND" => Reply { status: 207, headers: vec![], body: listing.into() },
            _ => Reply { status: 201, headers: vec![], body: String::new() },
        });
        let mut env = Env::new();
        env.options.insert("url".into(), base.clone().into());
        env.options.insert("username".into(), "bob".into());
        env.secrets.set("webdav.password", "pw");
        let r = reg();
        rename(&r, "webdav", &env.ctx(), "x", "x/a.png", "c d.png").unwrap();
        rx.recv().unwrap();
        let mv = rx.recv().unwrap();
        assert_eq!((mv.method.as_str(), mv.path.as_str(), mv.header("overwrite")), ("MOVE", "/x/a.png", Some("F")));
        assert_eq!(mv.header("destination"), Some(format!("{base}/x/c%20d.png").as_str()));
        assert!(rename(&r, "webdav", &env.ctx(), "x", "x/a.png", "b.png").is_err());
        assert_eq!(rx.recv().unwrap().method, "PROPFIND");
        assert_eq!(new_folder(&r, "webdav", &env.ctx(), "x", "new").unwrap(), "x/new");
        rx.recv().unwrap();
        let mk = rx.recv().unwrap();
        assert_eq!((mk.method.as_str(), mk.path.as_str()), ("MKCOL", "/x/new/"));
    }

    #[test]
    fn the_folder_as_a_setting() {
        let o = toml::Table::new();
        assert_eq!(folder_setting("s3", &o, "a/b"), Some(("path", "a/b".into())));
        assert_eq!(folder_setting("dropbox@Work", &o, "50%"), Some(("path", "/50%%".into())));
        assert_eq!(folder_setting("ftp", &o, "x"), Some(("subfolder", "x".into())));
        assert_eq!(folder_setting("google_drive", &o, ""), Some(("folder_id", String::new())));
        assert_eq!(folder_setting("google_drive", &o, "1AbC"), Some(("folder_id", "1AbC".into())));
        assert_eq!(folder_setting("imgur", &o, "x"), None);
        assert!(has_folders("ftp@Two") && !has_folders("s3"));
    }
}
