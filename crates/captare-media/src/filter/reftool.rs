//! Test helper: the reference ffmpeg executable (env `CAPTARE_REF_FFMPEG`, else `ffmpeg`
//! on PATH). Tests that need it print why and return when it is missing.

use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};

pub(crate) struct RefFfmpeg {
    pub exe: PathBuf,
    pub dir: tempfile::TempDir,
    /// Given before every command's own (see [`RefFfmpeg::without_avx512`]).
    before: Vec<&'static str>,
}

pub(crate) fn ffmpeg() -> Option<RefFfmpeg> {
    let exe = match std::env::var_os("CAPTARE_REF_FFMPEG") {
        Some(p) => PathBuf::from(p),
        None => PathBuf::from("ffmpeg"),
    };
    let ff = RefFfmpeg { exe, dir: tempfile::tempdir().expect("temp dir"), before: Vec::new() };
    match ff.try_output(&["-version"]) {
        Ok(o) if o.status.success() => Some(ff),
        _ => {
            eprintln!("reference ffmpeg not found (set CAPTARE_REF_FFMPEG or put ffmpeg on PATH); skipping");
            None
        }
    }
}

impl RefFfmpeg {
    /// FFmpeg without its AVX-512 code, which encodes and decodes some things differently: the
    /// same files and pictures on every processor (CI's have AVX-512), as with AVX2 at most.
    /// x264 is told so by its own option ([`crate::x264_banner::asm`]).
    #[cfg_attr(not(feature = "worker"), allow(dead_code))]
    pub fn without_avx512(mut self) -> RefFfmpeg {
        self.before = vec!["-cpuflags", "-avx512-avx512icl"];
        self
    }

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
        let out = self.output(args);
        assert!(out.status.success(), "ffmpeg {:?} failed:\n{}", args, String::from_utf8_lossy(&out.stderr));
        out.stdout
    }

    fn output(&self, args: &[&str]) -> std::process::Output {
        self.try_output(args).expect("run ffmpeg")
    }

    /// Runs ffmpeg to its end; an error when it can't be started. Now and then it stops for good as it starts, all its threads waiting
    /// for each other: then again.
    fn try_output(&self, args: &[&str]) -> std::io::Result<std::process::Output> {
        for _ in 0..3 {
            // (Reaped by try_wait, or by wait after kill.)
            #[allow(clippy::zombie_processes)]
            let mut child = Command::new(&self.exe)
                .args(["-hide_banner", "-nostdin", "-y"])
                .args(&self.before)
                .args(args)
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()?;
            fn all(mut r: impl std::io::Read + Send + 'static) -> std::thread::JoinHandle<Vec<u8>> {
                std::thread::spawn(move || {
                    let mut b = Vec::new();
                    r.read_to_end(&mut b).expect("read from ffmpeg");
                    b
                })
            }
            let (stdout, stderr) = (all(child.stdout.take().unwrap()), all(child.stderr.take().unwrap()));
            let since = std::time::Instant::now();
            let (mut status, mut wait) = (None, 1);
            while status.is_none() && since.elapsed().as_secs() < 100 {
                std::thread::sleep(std::time::Duration::from_millis(wait));
                wait = (wait * 2).min(20);
                status = child.try_wait().expect("wait for ffmpeg");
            }
            if status.is_none() {
                eprintln!("ffmpeg {args:?} goes on for too long");
                let _ = child.kill();
                let _ = child.wait();
            }
            let (stdout, stderr) = (stdout.join().unwrap(), stderr.join().unwrap());
            if let Some(status) = status {
                return Ok(std::process::Output { status, stdout, stderr });
            }
        }
        panic!("ffmpeg {args:?} never ends");
    }

    /// Runs ffmpeg and returns stderr (its log).
    pub fn run_log(&self, args: &[&str]) -> String {
        let out = self.output(args);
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
