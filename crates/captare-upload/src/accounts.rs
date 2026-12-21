//! More than one account per destination (ShareX keeps lists of FTP accounts, custom
//! uploaders and so on). An account of uploader `ftp` named `Work` has the id
//! `ftp@Work`: its options live in `config.uploaders["ftp@Work"]` and its secrets under
//! `ftp@Work.<field>`. [`AccountUploader`] hands the base uploader a view of the secrets
//! where those keys read as `ftp.<field>`, so no uploader needs to know about accounts.

use std::sync::Arc;

use anyhow::{Result, bail};
use captare_core::config::Secrets;

use crate::{Category, DataKind, SettingField, UploadContext, UploadData, UploadResult, Uploader, oauth};

/// `(base id, account name)` of an account id (`"ftp@Work"` → `("ftp", "Work")`).
pub fn split(id: &str) -> Option<(&str, &str)> {
    id.rsplit_once('@').filter(|(b, n)| !b.is_empty() && !n.is_empty())
}

pub fn id(base: &str, name: &str) -> String {
    format!("{base}@{name}")
}

/// A name the account id and its secret keys can carry: not empty, at most 40
/// characters, no `@`, `.` or control characters.
pub fn check_name(name: &str) -> Result<()> {
    let n = name.trim();
    if n.is_empty() {
        bail!("the account needs a name");
    }
    if n.chars().count() > 40 {
        bail!("the account name is too long (40 characters at most)");
    }
    if n.contains(['@', '.', '"', '\\']) || n.chars().any(char::is_control) {
        bail!("the account name cannot contain @ . \" or \\");
    }
    Ok(())
}

/// The secrets as the base uploader expects them: the account's `acct.<field>` keys
/// read as `base.<field>`; the base account's own keys are left out.
pub fn view(secrets: &Secrets, base: &str, acct: &str) -> Secrets {
    let (bp, ap) = (format!("{base}."), format!("{acct}."));
    let mut v = Secrets::default();
    for (k, val) in &secrets.values {
        if let Some(rest) = k.strip_prefix(&ap) {
            v.values.insert(format!("{bp}{rest}"), val.clone());
        } else if !k.starts_with(&bp) {
            v.values.insert(k.clone(), val.clone());
        }
    }
    v
}

/// Secrets an upload changed (`base.<field>`) back under the account's keys.
pub fn unmap(updated: Vec<(String, String)>, base: &str, acct: &str) -> Vec<(String, String)> {
    let bp = format!("{base}.");
    updated.into_iter().map(|(k, v)| match k.strip_prefix(&bp) {
        Some(rest) => (format!("{acct}.{rest}"), v),
        None => (k, v),
    }).collect()
}

/// A named second (third, …) account of `base`.
pub struct AccountUploader {
    pub base: Arc<dyn Uploader>,
    pub name: String,
}

impl AccountUploader {
    fn ids(&self) -> (String, String) {
        let b = self.base.id();
        let a = id(&b, &self.name);
        (b, a)
    }

    fn run<T>(&self, ctx: &UploadContext, f: impl FnOnce(&UploadContext) -> Result<T>) -> Result<T> {
        let (b, a) = self.ids();
        let secrets = view(ctx.secrets, &b, &a);
        let inner = UploadContext { secrets: &secrets, ..*ctx };
        f(&inner)
    }
}

impl Uploader for AccountUploader {
    fn id(&self) -> String {
        self.ids().1
    }
    fn name(&self) -> String {
        format!("{} ({})", self.base.name(), self.name)
    }
    fn kinds(&self) -> Vec<DataKind> {
        self.base.kinds()
    }
    fn fields(&self) -> Vec<SettingField> {
        self.base.fields()
    }
    fn is_configured(&self, options: &toml::Table, secrets: &Secrets) -> bool {
        let (b, a) = self.ids();
        self.base.is_configured(options, &view(secrets, &b, &a))
    }
    fn upload(&self, ctx: &UploadContext, data: &UploadData) -> Result<UploadResult> {
        let (b, a) = self.ids();
        let mut r = self.run(ctx, |c| self.base.upload(c, data))?;
        r.updated_secrets = unmap(std::mem::take(&mut r.updated_secrets), &b, &a);
        // History names the account ("Catbox (Work)"), not just its service.
        if r.host.is_empty() || r.host == self.base.name() {
            r.host = self.name();
        }
        Ok(r)
    }
    fn category(&self) -> Category {
        self.base.category()
    }
    fn help_url(&self) -> Option<&'static str> {
        self.base.help_url()
    }
    fn oauth(&self) -> Option<oauth::Flow> {
        self.base.oauth()
    }
    fn is_url_sharing(&self) -> bool {
        self.base.is_url_sharing()
    }
    fn share(&self, ctx: &UploadContext, url: &str) -> Result<String> {
        self.run(ctx, |c| self.base.share(c, url))
    }
    fn account(&self) -> Option<(String, String)> {
        Some((self.base.id(), self.name.clone()))
    }
    fn remote_actions(&self, remote: &crate::remote::Remote) -> Vec<crate::remote::RemoteAction> {
        self.base.remote_actions(remote)
    }
    fn remote_action(&self, ctx: &UploadContext, remote: &crate::remote::Remote, action: crate::remote::RemoteAction) -> Result<crate::remote::Done> {
        self.run(ctx, |c| self.base.remote_action(c, remote, action))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_and_secret_views() {
        assert_eq!(split("ftp@Work"), Some(("ftp", "Work")));
        assert_eq!(split("custom:A@b@Home"), Some(("custom:A@b", "Home")));
        assert_eq!(split("ftp"), None);
        assert_eq!(split("ftp@"), None);
        assert!(check_name("Work 2").is_ok());
        for bad in ["", " ", "a.b", "a@b", &"x".repeat(41)] {
            assert!(check_name(bad).is_err(), "{bad:?}");
        }
        let mut s = Secrets::default();
        s.set("ftp.password", "main");
        s.set("ftp@Work.password", "work");
        s.set("ftp@Work.key", "k");
        s.set("imgur.client_id", "c");
        let v = view(&s, "ftp", "ftp@Work");
        assert_eq!(v.get("ftp.password"), Some("work"));
        assert_eq!(v.get("ftp.key"), Some("k"));
        assert_eq!(v.get("imgur.client_id"), Some("c"));
        assert!(v.get("ftp@Work.password").is_none());
        let back = unmap(vec![("ftp.token".into(), "t".into()), ("other.x".into(), "y".into())], "ftp", "ftp@Work");
        assert_eq!(back, vec![("ftp@Work.token".to_string(), "t".to_string()), ("other.x".to_string(), "y".to_string())]);
    }

    #[test]
    fn registry_adds_accounts_of_uploaders_with_settings() {
        let mut r = crate::Registry::new(vec![]);
        r.add_accounts(["ftp@Work", "ftp@Home", "ftp@bad.name", "nosuch@X", "ftp"]);
        let a = r.accounts_of("ftp");
        assert_eq!(a, vec![("ftp@Work".to_string(), "Work".to_string()), ("ftp@Home".to_string(), "Home".to_string())]);
        let w = r.get("ftp@Work").unwrap();
        assert!(w.name().ends_with("(Work)"));
        assert_eq!(w.kinds(), r.get("ftp").unwrap().kinds());
        assert!(r.get("nosuch@X").is_none());
        assert_eq!(r.get("ftp@Work").unwrap().account(), Some(("ftp".to_string(), "Work".to_string())));
    }

    /// Needs secret `t.key`; uploads answer with it and refresh `t.token`.
    struct Fake;
    impl Uploader for Fake {
        fn id(&self) -> String {
            "t".into()
        }
        fn name(&self) -> String {
            "T".into()
        }
        fn kinds(&self) -> Vec<DataKind> {
            vec![DataKind::Text]
        }
        fn fields(&self) -> Vec<SettingField> {
            vec![SettingField::new("key", "Key", crate::FieldKind::Secret)]
        }
        fn is_configured(&self, _o: &toml::Table, s: &Secrets) -> bool {
            s.get("t.key").is_some()
        }
        fn upload(&self, ctx: &UploadContext, _d: &UploadData) -> Result<UploadResult> {
            let mut r = UploadResult::with_url("T", ctx.secret("t", "key").unwrap_or("none"), "");
            r.updated_secrets.push(("t.token".into(), "new".into()));
            Ok(r)
        }
    }

    #[test]
    fn account_uploads_use_the_account_secrets() {
        let base: Arc<dyn Uploader> = Arc::new(Fake);
        let acct = AccountUploader { base: base.clone(), name: "Work".into() };
        let mut s = Secrets::default();
        s.set("t.key", "main");
        let o = toml::Table::new();
        assert!(base.is_configured(&o, &s));
        assert!(!acct.is_configured(&o, &s), "the base account's key is not the account's");
        s.set("t@Work.key", "work");
        assert!(acct.is_configured(&o, &s));
        let settings = captare_core::config::UploadSettings::default();
        let cancel = std::sync::atomic::AtomicBool::new(false);
        let ctx = UploadContext { options: &o, secrets: &s, settings: &settings, progress: &|_, _| {}, cancel: &cancel, interact: None };
        let data = UploadData::Text { text: "x".into(), name: "x.txt".into() };
        let r = acct.upload(&ctx, &data).unwrap();
        assert_eq!(r.url.as_deref(), Some("work"));
        assert_eq!(r.host, acct.name());
        assert_eq!(r.updated_secrets, vec![("t@Work.token".to_string(), "new".to_string())]);
        assert_eq!(base.upload(&ctx, &data).unwrap().url.as_deref(), Some("main"));
    }
}
