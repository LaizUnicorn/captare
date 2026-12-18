//! The helper on a Windows without Media Foundation (the N editions without the Media Feature
//! Pack): a copy of the program that looks for the DLLs under names no Windows has.
#![cfg(all(windows, feature = "worker"))]

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

const HELPER: &str = env!("CARGO_BIN_EXE_captare-media");
const DLLS: [&str; 2] = ["mfplat.dll", "mfreadwrite.dll"];

/// The copy, in `dir`.
fn without(dir: &Path) -> PathBuf {
    let mut b = std::fs::read(HELPER).unwrap();
    for dll in DLLS {
        // The names of DLLs Windows loads with the program are in ASCII.
        assert!(!b.windows(dll.len()).any(|w| w.eq_ignore_ascii_case(dll.as_bytes())), "the helper can't start without {dll}");
        let wide: Vec<u8> = dll.encode_utf16().flat_map(u16::to_le_bytes).collect();
        let at: Vec<usize> = (0..b.len() - wide.len()).filter(|i| b[*i..].starts_with(&wide)).collect();
        assert!(!at.is_empty(), "{dll} is not loaded by name");
        at.iter().for_each(|i| b[*i] = b'x');
    }
    let p = dir.join("captare-media.exe");
    std::fs::write(&p, b).unwrap();
    p
}

fn run(exe: &Path, args: &[&str]) -> Output {
    Command::new(exe).args(args).stdin(Stdio::null()).output().unwrap()
}

fn said(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
}

#[test]
fn it_starts_and_records() {
    let dir = tempfile::tempdir().unwrap();
    let exe = without(dir.path());
    assert!(run(&exe, &["version"]).status.success());
    // An encoder that can't be tested is told from one that doesn't work.
    for codec in ["h264", "hevc"] {
        let o = run(&exe, &["test-encoder", "--encoder", "nvidia", "--codec", codec]);
        assert_eq!(o.status.code(), Some(3), "{}", said(&o));
        assert!(said(&o).contains("Media Feature Pack"), "{}", said(&o));
    }
    for (encoder, codec, format) in [("x264", "h264", "mp4"), ("x265", "hevc", "mkv"), ("vp9", "vp9", "webm"), ("", "", "lossless")] {
        let out = dir.path().join(format!("out.{format}"));
        let mut c = Command::new(&exe);
        c.args(["record", "--source", "gdi", "--rect", "0,0,64,64", "--fps", "10", "--cursor", "0"]);
        if !encoder.is_empty() {
            c.args(["--encoder", encoder, "--codec", codec, "--quality", "23"]);
        }
        let mut child = c.args(["--format", format, "--"]).arg(&out).stdin(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
        std::thread::sleep(std::time::Duration::from_secs(1));
        child.stdin.take().unwrap().write_all(b"q").unwrap();
        let o = child.wait_with_output().unwrap();
        assert!(o.status.success() && std::fs::metadata(&out).unwrap().len() > 0, "{format}: {}", said(&o));
    }
    // What was recorded is made into an animation and a video, and gets its sound.
    let text = |name: &str| dir.path().join(name).to_string_lossy().into_owned();
    let gif = run(&exe, &["animate", "--format", "gif", "--fps", "10", "--output", &text("a.gif"), &text("out.lossless")]);
    assert!(gif.status.success(), "{}", said(&gif));
    std::fs::write(text("sound.raw"), vec![0u8; 48000 * 8]).unwrap();
    let mux = run(&exe, &["mux-sound", "--video", &text("out.mp4"), "--track", &format!("{}:f32le:48000:2", text("sound.raw")), "--sound", "aac", "--output", &text("heard.mp4")]);
    assert!(mux.status.success(), "{}", said(&mux));
    // And the sound and the HEVC and VP9 pictures are played here.
    for (name, command) in [("heard.mp4", "sound"), ("out.mkv", "pictures"), ("out.webm", "pictures")] {
        let more: &[&str] = if command == "pictures" { &["--size", "64x64", "--fps", "10"] } else { &[] };
        let o = run(&exe, &[&[command, "--from", "0"], more, &[&text(name)]].concat());
        assert!(o.status.success() && o.stdout.len() >= 64 * 64 * 4, "{name}: {}", said(&o));
    }
}

#[test]
fn it_opens_what_it_decodes_itself() {
    let Some(ffmpeg) = std::env::var_os("CAPTARE_REF_FFMPEG") else { return };
    let dir = tempfile::tempdir().unwrap();
    let exe = without(dir.path());
    let text = |name: &str| dir.path().join(name).to_string_lossy().into_owned();
    let make = |name: &str, args: &[&str]| {
        let f = text(name);
        let clip = ["-v", "error", "-f", "lavfi", "-i", "testsrc2=size=160x96:rate=25:duration=1", "-f", "lavfi", "-i", "sine=duration=1:sample_rate=48000", "-pix_fmt", "yuv420p"];
        let o = Command::new(&ffmpeg).args(clip).args(args).arg(&f).output().unwrap();
        assert!(o.status.success(), "{name}: {}", said(&o));
        f
    };
    let convert = |preset: &str, from: &str, to: &str| run(&exe, &["convert", "--preset", preset, "--output", to, "--", from]);
    for (name, args) in [
        ("a.mpg", &["-c:v", "mpeg2video", "-c:a", "ac3"][..]),
        ("b.ts", &["-c:v", "mpeg1video", "-c:a", "aac"]),
        ("c.ts", &["-c:v", "libx265", "-x265-params", "log-level=error", "-c:a", "ac3"]),
        ("d.mp4", &["-c:v", "libx265", "-x265-params", "log-level=error", "-c:a", "aac"]),
        ("e.webm", &["-c:v", "libvpx", "-c:a", "libvorbis"]),
        ("f.webm", &["-c:v", "libvpx-vp9", "-c:a", "libopus"]),
        ("g.mkv", &["-c:v", "libaom-av1", "-cpu-used", "8", "-c:a", "flac"]),
        ("j.avi", &["-c:v", "mpeg4", "-c:a", "pcm_s16le"]),
    ] {
        let f = make(name, args);
        for preset in ["mp4-h264", "gif", "wav"] {
            let out = text(&format!("out.{preset}"));
            let o = convert(preset, &f, &out);
            assert!(o.status.success() && std::fs::metadata(&out).unwrap().len() > 1000, "{name} to {preset}: {}", said(&o));
        }
        let o = run(&exe, &["picture", "--at", "0.5", "--width", "64", &f]);
        assert!(o.status.success() && o.stdout.len() > 8, "{name}: {}", said(&o));
    }
    // What needs Windows names what is missing, and leaves nothing behind.
    for (name, args) in [
        ("h.mp4", &["-c:v", "libx264", "-c:a", "aac"][..]),
        ("i.ts", &["-c:v", "libx264", "-c:a", "aac"]),
        ("k.wmv", &["-c:v", "wmv2", "-c:a", "wmav2"]),
        ("l.mp3", &["-vn", "-c:a", "libmp3lame"]),
        ("m.wma", &["-vn", "-c:a", "wmav2"]),
    ] {
        let f = make(name, args);
        let (preset, out) = (if args[0] == "-vn" { "wav" } else { "mp4-h264" }, text("none"));
        let o = convert(preset, &f, &out);
        assert!(!o.status.success() && said(&o).contains("Media Feature Pack"), "{name}: {}", said(&o));
        assert!(!Path::new(&out).exists(), "{name}: a file was left");
        if preset != "wav" {
            let o = run(&exe, &["picture", "--at", "0", "--width", "64", &f]);
            assert!(!o.status.success() && said(&o).contains("Media Feature Pack"), "{name}: {}", said(&o));
        }
    }
    // The sound beside H.264 can still be taken out.
    let o = convert("wav", &text("h.mp4"), &text("h.wav"));
    assert!(o.status.success(), "{}", said(&o));
}
