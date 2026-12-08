use std::path::PathBuf;

/// The messages name their cause, so it is not given as the `source` too: "{:#}" would show
/// it twice.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("I/O error on {path}: {error}{}", io_hint(.path, .error))]
    Io {
        path: PathBuf,
        error: std::io::Error,
    },
    #[error("invalid configuration: {0}")]
    Config(String),
    #[error("history database error: {0}")]
    History(rusqlite::Error),
    #[error("unsafe path rejected: {0}")]
    UnsafePath(String),
    #[error("{0}")]
    Other(String),
}

impl Error {
    pub fn io(path: impl Into<PathBuf>, error: std::io::Error) -> Self {
        Error::Io { path: path.into(), error }
    }
}

impl From<rusqlite::Error> for Error {
    fn from(e: rusqlite::Error) -> Self {
        Error::History(e)
    }
}

/// Windows' Controlled folder access (Defender ransomware protection) refuses writes by
/// programs it doesn't know into Pictures, Documents and other protected folders, and the
/// program only sees "file not found" or "access denied". Name the likely cause when a
/// write into a folder that exists fails that way.
fn io_hint(path: &std::path::Path, source: &std::io::Error) -> &'static str {
    use std::io::ErrorKind;
    let in_existing_folder = path.parent().is_some_and(|p| p.is_dir()) || path.is_dir();
    if cfg!(windows) && in_existing_folder && matches!(source.kind(), ErrorKind::NotFound | ErrorKind::PermissionDenied) {
        " (Windows may be blocking Captare from this folder: if Controlled folder access is on, allow Captare in Windows Security > Virus & threat protection > Ransomware protection, or choose another folder)"
    } else {
        ""
    }
}

pub type Result<T, E = Error> = std::result::Result<T, E>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn causes_are_told_once() {
        use std::error::Error as _;
        let io = Error::io("captare-no-such-folder-xyz/a.png", std::io::Error::other("disk full"));
        assert!(io.to_string().ends_with("a.png: disk full") && io.source().is_none());
        let history = Error::from(rusqlite::Error::InvalidQuery);
        assert!(history.to_string().len() > "history database error: ".len() && history.source().is_none());
    }

    #[test]
    fn blocked_write_names_controlled_folder_access() {
        let dir = std::env::temp_dir();
        let blocked = Error::io(dir.join("captare-hint-test.png"), std::io::Error::from(std::io::ErrorKind::NotFound)).to_string();
        assert_eq!(blocked.contains("Controlled folder access"), cfg!(windows), "{blocked}");
        // A folder that doesn't exist really is "not found": no hint.
        let missing = Error::io(dir.join("captare-no-such-folder-xyz/a.png"), std::io::Error::from(std::io::ErrorKind::NotFound)).to_string();
        assert!(!missing.contains("Controlled folder access"), "{missing}");
    }
}
