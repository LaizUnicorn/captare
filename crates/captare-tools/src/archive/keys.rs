//! Keys for encrypted archives. Archives are standard age files, so `age` 1.3+ and `rage`
//! open them too: post-quantum keys are age's hybrid `mlkem768x25519` (ML-KEM-768 +
//! X25519, `age1pq1…`), classic keys are X25519 (`age1…`).

use std::io::BufReader;
use std::path::Path;
use std::str::FromStr;

use age::secrecy::{ExposeSecret, SecretString};
use anyhow::{anyhow, bail, Context, Result};

/// The kind of a public key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyKind {
    /// Hybrid ML-KEM-768 + X25519.
    PostQuantum,
    /// X25519 only.
    Classic,
}

/// A new key pair. The private key is shown to the user once and saved where they choose;
/// Captare keeps only the public key.
pub struct KeyPair {
    pub kind: KeyKind,
    pub public: String,
    pub private: SecretString,
}

impl KeyPair {
    pub fn generate(kind: KeyKind) -> KeyPair {
        match kind {
            KeyKind::PostQuantum => {
                let id = age::pq::Identity::generate();
                KeyPair { kind, public: id.to_public().to_string(), private: id.to_string() }
            }
            // Classic keys only when the user picks them (tools without post-quantum support).
            #[allow(deprecated)]
            KeyKind::Classic => {
                let id = age::x25519::Identity::generate();
                KeyPair { kind, public: id.to_public().to_string(), private: id.to_string() }
            }
        }
    }

    /// The private key as an age identity file (what `age-keygen` writes).
    pub fn identity_file_text(&self) -> String {
        let created = chrono::Local::now().format("%Y-%m-%dT%H:%M:%S%:z");
        let kind = match self.kind {
            KeyKind::PostQuantum => "post-quantum (ML-KEM-768 + X25519)",
            KeyKind::Classic => "classic (X25519)",
        };
        format!(
            "# Captare archive key, {kind}\n# created: {created}\n# public key: {}\n# Keep this file safe: without it the archives locked to this key can't be opened.\n{}\n",
            self.public,
            self.private.expose_secret()
        )
    }
}

/// What kind of public key `key` is, or why it isn't one.
#[allow(deprecated)] // classic keys are still read: the user may choose them
pub fn parse_public(key: &str) -> Result<KeyKind> {
    let key = key.trim();
    if age::pq::Recipient::from_str(key).is_ok() {
        Ok(KeyKind::PostQuantum)
    } else if age::x25519::Recipient::from_str(key).is_ok() {
        Ok(KeyKind::Classic)
    } else if key.starts_with("AGE-SECRET-KEY") {
        bail!("this is a private key; paste the public key (age1…) instead")
    } else {
        bail!("not an age public key (age1pq1… or age1…)")
    }
}

/// Recipients for an archive: the keys of the `preferred` kind, or, when there are none,
/// the keys of the other kind (post-quantum and classic keys can't be mixed in one age
/// file). Returns the kind used.
#[allow(deprecated)] // classic keys are used only when chosen or the only ones set
pub fn recipients(keys: &[String], preferred: KeyKind) -> Result<(KeyKind, Vec<Box<dyn age::Recipient + Send>>)> {
    let parsed: Vec<(KeyKind, &str)> = keys
        .iter()
        .map(|k| k.trim())
        .filter(|k| !k.is_empty())
        .filter_map(|k| parse_public(k).inspect_err(|e| log::warn!("archive encryption: leaving out a key: {e}")).ok().map(|kind| (kind, k)))
        .collect();
    let has = |kind| parsed.iter().any(|(k, _)| *k == kind);
    let kind = if has(preferred) {
        preferred
    } else if parsed.is_empty() {
        if keys.iter().any(|k| !k.trim().is_empty()) {
            bail!("none of the public keys set for archive encryption is valid")
        }
        bail!("no public key is set for archive encryption")
    } else {
        let other = if preferred == KeyKind::PostQuantum { KeyKind::Classic } else { KeyKind::PostQuantum };
        log::warn!("archive encryption: no {preferred:?} key, using the {other:?} keys");
        other
    };
    let mut out: Vec<Box<dyn age::Recipient + Send>> = Vec::new();
    for (_, k) in parsed.into_iter().filter(|(k, _)| *k == kind) {
        match kind {
            KeyKind::PostQuantum => out.push(Box::new(age::pq::Recipient::from_str(k).map_err(|e| anyhow!("{e}"))?)),
            KeyKind::Classic => out.push(Box::new(age::x25519::Recipient::from_str(k).map_err(|e| anyhow!("{e}"))?)),
        }
    }
    log::debug!("archive encryption: {} {kind:?} keys", out.len());
    Ok((kind, out))
}

/// The private keys in an age identity file (one key per line, `#` comments).
pub fn load_identities(path: &Path) -> Result<Vec<Box<dyn age::Identity + Send + Sync>>> {
    let file = std::fs::File::open(path).with_context(|| format!("can't open the key file {}", path.display()))?;
    let ids = age::IdentityFile::from_buffer(BufReader::new(file))
        .context("not an age key file")?
        .into_identities()
        .map_err(|e| anyhow!("{e}"))?;
    if ids.is_empty() {
        bail!("the key file has no private key");
    }
    log::debug!("{} private keys in {}", ids.len(), path.display());
    Ok(ids)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generated_keys_parse_and_pick_post_quantum_first() {
        let pq = KeyPair::generate(KeyKind::PostQuantum);
        let classic = KeyPair::generate(KeyKind::Classic);
        assert!(pq.public.starts_with("age1pq1"));
        assert_eq!(parse_public(&pq.public).unwrap(), KeyKind::PostQuantum);
        assert_eq!(parse_public(&classic.public).unwrap(), KeyKind::Classic);
        assert!(parse_public(pq.private.expose_secret()).is_err());
        let keys = vec![classic.public.clone(), pq.public.clone()];
        assert_eq!(recipients(&keys, KeyKind::PostQuantum).unwrap().0, KeyKind::PostQuantum);
        assert_eq!(recipients(&keys, KeyKind::Classic).unwrap().0, KeyKind::Classic);
        // Falls back to the kind that is there.
        assert_eq!(recipients(&keys[..1], KeyKind::PostQuantum).unwrap().0, KeyKind::Classic);
        assert!(recipients(&[], KeyKind::PostQuantum).is_err());
        // A key that is set but broken is not reported as no key at all.
        let bad = recipients(&["age1notakey".into()], KeyKind::PostQuantum).err().unwrap().to_string();
        assert!(bad.contains("valid"), "{bad}");
        assert!(pq.identity_file_text().contains(&pq.public));
    }
}
