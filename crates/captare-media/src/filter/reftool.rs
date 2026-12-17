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

/// An MP4 whose video's edit list is `edits` (seconds it plays, seconds it starts at).
pub(crate) fn edited(path: &str, edits: &[(f64, f64)]) {
    fn find(b: &[u8], from: usize, to: usize, kind: &[u8]) -> (usize, usize) {
        let mut i = from;
        while i < to {
            let n = u32::from_be_bytes(b[i..i + 4].try_into().unwrap()) as usize;
            if &b[i + 4..i + 8] == kind {
                return (i, i + n);
            }
            i += n;
        }
        panic!("no {}", String::from_utf8_lossy(kind));
    }
    let mut b = std::fs::read(path).unwrap();
    let moov = find(&b, 0, b.len(), b"moov");
    assert_eq!(moov.1, b.len(), "moov is not at the end");
    let trak = find(&b, moov.0 + 8, moov.1, b"trak");
    let edts = find(&b, trak.0 + 8, trak.1, b"edts");
    let mdia = find(&b, trak.0 + 8, trak.1, b"mdia");
    let scale = |at: usize| u32::from_be_bytes(b[at..at + 4].try_into().unwrap()) as f64;
    let movie = scale(find(&b, moov.0 + 8, moov.1, b"mvhd").0 + 20);
    let media = scale(find(&b, mdia.0 + 8, mdia.1, b"mdhd").0 + 20);
    let mut e = Vec::new();
    for (secs, from) in edits {
        e.extend(((secs * movie).round() as u32).to_be_bytes());
        e.extend(((from * media).round() as i32).to_be_bytes());
        e.extend([0, 1, 0, 0]);
    }
    let mut list = ((e.len() + 24) as u32).to_be_bytes().to_vec();
    list.extend(b"edts");
    list.extend(((e.len() + 16) as u32).to_be_bytes());
    list.extend(b"elst");
    list.extend([0; 4]);
    list.extend((edits.len() as u32).to_be_bytes());
    list.extend(e);
    let more = list.len() as i64 - (edts.1 - edts.0) as i64;
    b.splice(edts.0..edts.1, list);
    for at in [moov.0, trak.0] {
        let n = u32::from_be_bytes(b[at..at + 4].try_into().unwrap()) as i64 + more;
        b[at..at + 4].copy_from_slice(&(n as u32).to_be_bytes());
    }
    std::fs::write(path, b).unwrap();
}
