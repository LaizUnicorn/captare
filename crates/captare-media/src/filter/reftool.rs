//! Test helper: the reference ffmpeg executable (env `CAPTARE_REF_FFMPEG`, else `ffmpeg`
//! on PATH). Tests that need it print why and return when it is missing.

use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};

pub(crate) struct RefFfmpeg {
    exe: PathBuf,
    pub dir: tempfile::TempDir,
}

pub(crate) fn ffmpeg() -> Option<RefFfmpeg> {
    let exe = match std::env::var_os("CAPTARE_REF_FFMPEG") {
        Some(p) => PathBuf::from(p),
        None => PathBuf::from("ffmpeg"),
    };
    match Command::new(&exe).arg("-version").stdout(Stdio::null()).stderr(Stdio::null()).status() {
        Ok(s) if s.success() => Some(RefFfmpeg { exe, dir: tempfile::tempdir().expect("temp dir") }),
        _ => {
            eprintln!("reference ffmpeg not found (set CAPTARE_REF_FFMPEG or put ffmpeg on PATH); skipping");
            None
        }
    }
}

impl RefFfmpeg {
    /// A path in the scratch directory.
    pub fn path(&self, name: &str) -> String {
        self.dir.path().join(name).to_string_lossy().into_owned()
    }

    /// Writes `data` to a scratch file and returns its path.
    pub fn file(&self, name: &str, data: &[u8]) -> String {
        let p = self.path(name);
        std::fs::File::create(&p).and_then(|mut f| f.write_all(data)).expect("write scratch file");
        p
    }

    /// Runs ffmpeg and returns stdout; panics with stderr on failure.
    pub fn run(&self, args: &[&str]) -> Vec<u8> {
        let out = Command::new(&self.exe)
            .args(["-hide_banner", "-nostdin", "-y"])
            .args(args)
            .stdin(Stdio::null())
            .output()
            .expect("run ffmpeg");
        assert!(out.status.success(), "ffmpeg {:?} failed:\n{}", args, String::from_utf8_lossy(&out.stderr));
        out.stdout
    }

    /// Runs ffmpeg and returns stderr (its log).
    pub fn run_log(&self, args: &[&str]) -> String {
        let out = Command::new(&self.exe)
            .args(["-hide_banner", "-nostdin", "-y"])
            .args(args)
            .stdin(Stdio::null())
            .output()
            .expect("run ffmpeg");
        assert!(out.status.success(), "ffmpeg {:?} failed:\n{}", args, String::from_utf8_lossy(&out.stderr));
        String::from_utf8_lossy(&out.stderr).into_owned()
    }
}
