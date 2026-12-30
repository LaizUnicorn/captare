//! Which names are taken where an upload goes, so that it never replaces a file there
//! (many services do that without a word).

use std::collections::HashSet;

use super::*;
use crate::builtin::ftp::remote_segments;

/// The names that are taken in the folder an upload goes to.
#[derive(Debug, Clone, Default)]
pub struct There {
    /// In lower case: servers on Windows don't tell `A.png` from `a.png`.
    names: HashSet<String>,
    /// Files are stored without their extension.
    bare: bool,
}

impl There {
    pub fn new(names: impl IntoIterator<Item = String>) -> There {
        There { names: names.into_iter().map(|n| n.to_lowercase()).collect(), bare: false }
    }

    /// What `name` is stored as.
    fn key(&self, name: &str) -> String {
        let name = captare_core::fsutil::sanitize_file_name(name);
        let name = if self.bare { Path::new(&name).file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or(name) } else { name };
        name.to_lowercase()
    }

    pub fn has(&self, name: &str) -> bool {
        self.names.contains(&self.key(name))
    }

    /// Take `name`; false when it was taken before.
    pub fn take(&mut self, name: &str) -> bool {
        let key = self.key(name);
        self.names.insert(key)
    }

    /// `name`, or `name (1)`, `name (2)`, … when it is taken. It is taken from now on.
    pub fn free(&mut self, name: &str) -> String {
        if self.take(name) {
            return name.to_string();
        }
        let p = Path::new(name);
        let stem = p.file_stem().unwrap_or_default().to_string_lossy();
        let ext = p.extension().map(|e| format!(".{}", e.to_string_lossy())).unwrap_or_default();
        // One of these is free: there are more of them than names.
        (1..=self.names.len() + 1).map(|i| format!("{stem} ({i}){ext}")).find(|n| self.take(n)).unwrap_or_else(|| name.to_string())
    }
}

/// The folder (as [`list`] takes it) an upload to `id` goes to now.
fn folder(id: &str, ctx: &UploadContext) -> String {
    let path = |default: &str| remote_segments(&ctx.opt_explicit("path", default), "").join("/");
    match id {
        "s3" | "gcs" | "azure" | "b2" => path("%y/%mo"),
        "webdav" | "onedrive" => path("Captare/%y-%mo"),
        "dropbox" => path("/Captare/%y-%mo"),
        "ftp" => remote_segments(&ctx.opt_explicit("subfolder", "%y-%mo"), ctx.opt("host").trim()).join("/"),
        "google_drive" => ctx.opt("folder_id"),
        _ => path(""),
    }
}

/// What all of `names` begin with, their extensions left out: files numbered after them
/// begin with it too.
fn common_start(names: &[String]) -> String {
    let mut stems = names.iter().map(|n| {
        let n = captare_core::fsutil::sanitize_file_name(n);
        Path::new(&n).file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or(n)
    });
    let mut start = stems.next().unwrap_or_default();
    for s in stems {
        let same: usize = start.chars().zip(s.chars()).take_while(|(a, b)| a == b).map(|(a, _)| a.len_utf8()).sum();
        start.truncate(same);
    }
    start
}

/// The names taken where uploads of `names` to `id` would go; `None` for destinations that
/// don't store files by name (or can't tell). Object storage is only asked for names that
/// begin like these.
pub fn names_there(registry: &Registry, id: &str, ctx: &UploadContext, names: &[String]) -> Result<Option<There>> {
    let (base, account) = crate::accounts::split(id).map_or((id, false), |(b, _)| (b, true));
    if names.is_empty() || !(base == "smb" || BROWSABLE.contains(&base)) {
        return Ok(None);
    }
    if account {
        return via_account(id, base, ctx, |c| names_there(registry, base, c, names));
    }
    if base == "smb" {
        check(registry, id, ctx)?;
        return Ok(Some(There::new(crate::builtin::smb_names(ctx)?)));
    }
    let dir = folder(id, ctx);
    let found = list_from(registry, id, ctx, &dir, &common_start(names))?;
    log::debug!("{id}: {} names in {} looked at", found.len(), shown(id, &dir));
    Ok(Some(There { bare: id == "s3" && ctx.opt_bool("remove_extension", false), ..There::new(found.into_iter().map(|e| e.name)) }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mock::{Env, Reply, serve};

    fn names(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn a_taken_name_gets_a_number() {
        let mut t = There::new(names(&["Shot.png", "shot (1).png", "notes"]));
        assert_eq!(t.free("shot.png"), "shot (2).png");
        // Taken by the one before.
        assert_eq!(t.free("shot.png"), "shot (3).png");
        assert_eq!((t.free("notes"), t.free("new.png"), t.free("new.png")), ("notes (1)".into(), "new.png".into(), "new (1).png".into()));
        // Stored without extensions: another kind of file is in the way too.
        let mut t = There { bare: true, ..There::new(names(&["shot"])) };
        assert!(t.has("shot.png") && t.has("shot.jpg") && !t.has("shots.png"));
        assert_eq!(t.free("shot.png"), "shot (1).png");
    }

    #[test]
    fn the_common_start_holds_the_numbered_names() {
        assert_eq!(common_start(&names(&["shot.png"])), "shot");
        assert_eq!(common_start(&names(&["été 1.png", "été 2.png", "étage.png"])), "ét");
        assert_eq!(common_start(&names(&["a.png", "b.png"])), "");
    }

    #[test]
    fn object_storage_is_asked_for_these_names_only() {
        let (base, rx) = serve(1, |_| Reply::ok("<ListBucketResult><Contents><Key>shots/a.png</Key><Size>1</Size></Contents></ListBucketResult>"));
        let mut env = Env::new();
        for (k, v) in [("endpoint", base.as_str()), ("bucket", "b"), ("path", "shots")] {
            env.options.insert(k.into(), v.into());
        }
        env.options.insert("path_style".into(), true.into());
        env.secrets.set("s3.access_key", "AK");
        env.secrets.set("s3.secret_key", "SK");
        let there = names_there(&Registry::new(vec![]), "s3", &env.ctx(), &names(&["a.png"])).unwrap().unwrap();
        assert!(there.has("A.png") && !there.has("b.png"));
        assert!(rx.recv().unwrap().path.contains("prefix=shots%2Fa"));
    }

    #[test]
    fn a_local_folder_with_a_dated_name_is_looked_at() {
        let dir = tempfile::tempdir().unwrap();
        let sub = dir.path().join(remote_segments("%y-%mo", "").join("/"));
        std::fs::create_dir(&sub).unwrap();
        std::fs::write(sub.join("a.png"), b"1").unwrap();
        let mut env = Env::new();
        env.options.insert("directory".into(), dir.path().display().to_string().into());
        env.options.insert("path".into(), "%y-%mo".into());
        let look = |env: &Env| names_there(&Registry::new(vec![]), "shared_folder", &env.ctx(), &names(&["a.png"]));
        assert!(look(&env).unwrap().unwrap().has("a.png"));
        // No such folder yet: nothing is known, which is no reason to stop the upload.
        env.options.insert("path".into(), "none".into());
        assert!(look(&env).is_err());
        // Image hosts give files names of their own.
        assert!(names_there(&Registry::new(vec![]), "imgur", &env.ctx(), &names(&["a.png"])).unwrap().is_none());
    }
}
