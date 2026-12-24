//! Tests for remux.rs: every function against the reference ffmpeg running the command
//! Captare ran, on files that ffmpeg makes at test time.
//!
//! Rust port of FFmpeg (LGPL-2.1-or-later), see NOTICE.

use super::*;
use crate::demux::mp4::tests::{box_diff, ffmpeg, p, run};
use std::process::Command;

fn cancel() -> AtomicBool {
    AtomicBool::new(false)
}

fn bitexact() -> CopyOptions {
    CopyOptions { bitexact: true }
}

/// The inputs, made once per test into `dir`.
fn make(ff: &Path, dir: &Path, name: &str) -> PathBuf {
    let out = dir.join(name);
    if out.exists() {
        return out;
    }
    let src = "testsrc=size=320x240:rate=30:duration=3";
    let sine = "sine=frequency=440:sample_rate=48000:duration=3";
    let x264 = ["-c:v", "libx264", "-preset", "veryfast", "-bf", "3", "-g", "30", "-pix_fmt", "yuv420p"];
    let mut a: Vec<&str> = Vec::new();
    let tmp;
    match name {
        // H.264 with B-frames + AAC
        "h264.mp4" | "h264.mkv" | "h264.mov" | "clip.3gp" | "clip.m4v" => {
            a.extend(["-f", "lavfi", "-i", src, "-f", "lavfi", "-i", sine]);
            a.extend(x264);
            a.extend(["-c:a", "aac", "-b:a", "96k"]);
        }
        "h264b.mp4" => {
            // a second part made the same way (other picture)
            a.extend(["-f", "lavfi", "-i", "testsrc2=size=320x240:rate=30:duration=2", "-f", "lavfi", "-i", "sine=frequency=880:sample_rate=48000:duration=2"]);
            a.extend(x264);
            a.extend(["-c:a", "aac", "-b:a", "96k"]);
        }
        "h264c.mp4" => {
            a.extend(["-f", "lavfi", "-i", "testsrc=size=320x240:rate=30:duration=1.5", "-f", "lavfi", "-i", "sine=frequency=660:sample_rate=48000:duration=1.5"]);
            a.extend(x264);
            a.extend(["-c:a", "aac", "-b:a", "96k"]);
        }
        "ntsc.mp4" => {
            a.extend(["-f", "lavfi", "-i", "testsrc=size=320x240:rate=30000/1001:duration=3", "-f", "lavfi", "-i", sine]);
            a.extend(x264);
            a.extend(["-c:a", "aac"]);
        }
        "hevc.mp4" | "hevc.mkv" => {
            a.extend(["-f", "lavfi", "-i", src, "-f", "lavfi", "-i", sine]);
            a.extend(["-c:v", "libx265", "-preset", "ultrafast", "-x265-params", "log-level=error:bframes=2:keyint=30", "-tag:v", "hvc1", "-pix_fmt", "yuv420p", "-c:a", "aac"]);
        }
        "vp9.webm" | "vp9b.webm" => {
            a.extend(["-f", "lavfi", "-i", if name == "vp9.webm" { src } else { "testsrc2=size=320x240:rate=30:duration=2" }, "-f", "lavfi", "-i", sine]);
            a.extend(["-c:v", "libvpx-vp9", "-deadline", "realtime", "-cpu-used", "8", "-g", "30", "-b:v", "300k", "-c:a", "libopus"]);
        }
        "opus.mkv" | "opusb.mkv" => {
            a.extend(["-f", "lavfi", "-i", if name == "opus.mkv" { src } else { "testsrc2=size=320x240:rate=30:duration=2" }, "-f", "lavfi", "-i", sine]);
            a.extend(x264);
            a.extend(["-c:a", "libopus"]);
        }
        "aacb.mkv" => {
            a.extend(["-f", "lavfi", "-i", "testsrc2=size=320x240:rate=30:duration=2", "-f", "lavfi", "-i", sine]);
            a.extend(x264);
            a.extend(["-c:a", "aac", "-t", "2"]);
        }
        "audio.m4a" => a.extend(["-f", "lavfi", "-i", sine, "-c:a", "aac"]),
        "video.webm" => a.extend(["-f", "lavfi", "-i", src, "-c:v", "libvpx-vp9", "-deadline", "realtime", "-cpu-used", "8", "-g", "30", "-b:v", "300k"]),
        "audio.mka" => a.extend(["-f", "lavfi", "-i", sine, "-c:a", "libopus"]),
        "video.mp4" => {
            a.extend(["-f", "lavfi", "-i", src]);
            a.extend(x264);
        }
        // a display matrix on copied video (an encode would turn the pictures instead)
        "rot90.mp4" | "rot180.mp4" | "rotphone.mp4" | "rot90.mkv" => {
            let src_file = make(ff, dir, "h264.mp4");
            tmp = src_file;
            let deg = match name {
                "rot180.mp4" => "180",
                // a phone held upright: stored lying down, turned 90 degrees clockwise
                "rotphone.mp4" => "-90",
                _ => "90",
            };
            a.extend(["-display_rotation", deg, "-i", p(&tmp), "-c", "copy"]);
        }
        "cut.mp4" => {
            // an edit list starting inside a GOP
            let src_file = make(ff, dir, "h264.mp4");
            tmp = src_file;
            a.extend(["-ss", "0.5", "-i", p(&tmp), "-c", "copy"]);
        }
        "av1.mp4" | "vp9.mp4" => {
            a.extend(["-f", "lavfi", "-i", src, "-f", "lavfi", "-i", sine, "-c:a", "aac", "-pix_fmt", "yuv420p"]);
            a.extend(if name == "av1.mp4" { ["-c:v", "libaom-av1", "-cpu-used", "8", "-g", "30"] } else { ["-c:v", "libvpx-vp9", "-cpu-used", "8", "-g", "30"] });
        }
        // Already cut, by Captare and by FFmpeg; with edits of several parts; and cut parts joined.
        "trimmed.mp4" => {
            trim(&make(ff, dir, "h264.mp4"), &out, 0.7, 2.6, &cancel()).unwrap();
            return out;
        }
        "parts.mp4" => {
            std::fs::copy(make(ff, dir, "h264.mp4"), &out).unwrap();
            crate::filter::reftool::edited(p(&out), &[(0.6, 1.4), (0.5, 2.2), (0.8, 0.3)]);
            return out;
        }
        "joined.mp4" => {
            join(&[make(ff, dir, "cut.mp4"), make(ff, dir, "trimmed.mp4")], &out, &cancel()).unwrap();
            return out;
        }
        "mpeg4.mp4" => {
            a.extend(["-f", "lavfi", "-i", src, "-f", "lavfi", "-i", sine, "-c:v", "mpeg4", "-bf", "1", "-c:a", "aac"]);
        }
        _ => panic!("no recipe for {name}"),
    }
    a.push(p(&out));
    run(ff, &a);
    out
}

/// A Matroska file written to a pipe: no Duration, no Cues.
fn make_piped(ff: &Path, dir: &Path, name: &str, video: &[&str], audio: &[&str]) -> PathBuf {
    let out = dir.join(name);
    let mut args: Vec<&str> = vec!["-hide_banner", "-nostdin", "-v", "error", "-f", "lavfi", "-i", "testsrc=size=320x240:rate=30:duration=2.5"];
    if !audio.is_empty() {
        args.extend(["-f", "lavfi", "-i", "sine=frequency=440:sample_rate=48000:duration=2.5"]);
    }
    args.extend(video);
    args.extend(audio);
    args.extend(["-f", "matroska", "-"]);
    let o = Command::new(ff).args(&args).output().expect("running ffmpeg");
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    std::fs::write(&out, o.stdout).unwrap();
    out
}

// ------------------------------------------------------------------------------------------
// probe
// ------------------------------------------------------------------------------------------

/// The values Captare's parse_summary took from ffmpeg's summary (a port of it, for tests).
fn ffmpeg_summary(ff: &Path, path: &Path) -> (Option<f64>, u32, u32, f64, String, bool, f64) {
    let o = Command::new(ff).args(["-hide_banner", "-nostdin", "-i", p(path)]).output().unwrap();
    let text = String::from_utf8_lossy(&o.stderr).into_owned();
    let mut dur = None;
    let (mut w, mut h, mut fps, mut codec, mut audio, mut rot) = (0u32, 0u32, 0.0f64, String::new(), false, 0.0f64);
    let mut seen_video = false;
    let mut in_video = false;
    for line in text.lines() {
        let l = line.trim();
        if let Some(rest) = l.strip_prefix("Duration:") {
            let t = rest.split(',').next().unwrap().trim();
            if t != "N/A" {
                let f: Vec<f64> = t.split(':').map(|x| x.parse().unwrap()).collect();
                dur = Some(f[0] * 3600.0 + f[1] * 60.0 + f[2]);
            }
        }
        if l.starts_with("Stream #") {
            in_video = false;
            if let Some(i) = l.find("Video: ") {
                if !seen_video {
                    seen_video = true;
                    in_video = true;
                    let v = &l[i + 7..];
                    codec = v.split([' ', ',']).next().unwrap().to_string();
                    for f in v.split(", ") {
                        let first = f.split_whitespace().next().unwrap_or("");
                        if let Some((a, b)) = first.split_once('x')
                            && let (Ok(a), Ok(b)) = (a.parse::<u32>(), b.parse::<u32>())
                            && w == 0
                        {
                            (w, h) = (a, b);
                        }
                    }
                    let parts: Vec<&str> = v.split(", ").collect();
                    let get = |unit: &str| parts.iter().find_map(|f| f.strip_suffix(unit).and_then(|n| n.trim().parse::<f64>().ok()));
                    fps = get(" fps").or_else(|| get(" tbr")).unwrap_or(0.0);
                }
            } else if let Some(i) = l.find("Audio: ") {
                audio = true;
                if !seen_video && codec.is_empty() {
                    codec = l[i + 7..].split([' ', ',']).next().unwrap().to_string();
                }
            }
        }
        if in_video && let Some(i) = l.find("rotation of ") {
            rot = l[i + 12..].split_whitespace().next().unwrap().parse().unwrap();
        }
    }
    if (rot.abs() % 180.0 - 90.0_f64).abs() < 1.0 {
        (w, h) = (h, w);
    }
    (dur, w, h, fps, codec, audio, rot)
}

/// What Captare's measure_duration printed: the last out_time_us of -progress.
fn ffmpeg_measured(ff: &Path, path: &Path) -> Option<f64> {
    let out = run(ff, &["-v", "error", "-i", p(path), "-map", "0:v?", "-map", "0:a?", "-c", "copy", "-progress", "pipe:1", "-f", "null", "-"]);
    let us: i64 = out.lines().filter_map(|l| l.strip_prefix("out_time_us=")).next_back()?.trim().parse().ok()?;
    (us > 0).then_some(us as f64 / 1e6)
}

#[test]
fn remux_probe_matches_ffmpeg() {
    let Some(ff) = ffmpeg() else { return };
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    let mut files: Vec<PathBuf> = ["h264.mp4", "h264.mkv", "h264.mov", "ntsc.mp4", "hevc.mp4", "vp9.webm", "opus.mkv", "audio.m4a", "audio.mka", "video.mp4", "rot90.mp4", "rot180.mp4", "rotphone.mp4", "rot90.mkv", "cut.mp4", "mpeg4.mp4"]
        .iter()
        .map(|n| make(&ff, d, n))
        .collect();
    files.push(make_piped(&ff, d, "pipe-mpeg4.mkv", &["-c:v", "mpeg4", "-r", "10"], &[]));
    files.push(make_piped(&ff, d, "pipe-x264.mkv", &["-c:v", "libx264", "-preset", "veryfast", "-bf", "2", "-pix_fmt", "yuv420p"], &["-c:a", "libopus"]));
    files.push(make_piped(&ff, d, "pipe-vp9.webm", &["-c:v", "libvpx-vp9", "-deadline", "realtime", "-cpu-used", "8"], &["-c:a", "libopus"]));
    let mut bad = Vec::new();
    for f in &files {
        let ours = probe(f).unwrap_or_else(|e| panic!("{}: {e:#}", f.display()));
        let (dur, w, h, fps, codec, audio, rot) = ffmpeg_summary(&ff, f);
        let want_dur = match dur.filter(|&d| d > 0.0) {
            Some(d) => d,
            None => ffmpeg_measured(&ff, f).unwrap_or(0.0),
        };
        let got = (ours.duration_secs, ours.width, ours.height, ours.fps, ours.codec.clone(), ours.has_audio, ours.rotation);
        let want = (want_dur, w, h, fps, codec, audio, rot);
        let name = f.file_name().unwrap().to_string_lossy().into_owned();
        if (got.0 - want.0).abs() > 1e-9 || got.1 != want.1 || got.2 != want.2 || (got.3 - want.3).abs() > 1e-9 || got.4 != want.4 || got.5 != want.5 || (got.6 - want.6).abs() > 1e-9 {
            bad.push(format!("{name}: ours {got:?} ffmpeg {want:?}"));
        } else {
            eprintln!("probe {name}: {got:?}");
        }
    }
    assert!(bad.is_empty(), "probe differs:\n{}", bad.join("\n"));
}

#[test]
fn remux_autorotate_angles() {
    let mk = |r: f64| ProbeInfo { rotation: r, ..ProbeInfo::default() };
    assert_eq!(mk(0.0).autorotate_degrees(), 0);
    assert_eq!(mk(-90.0).autorotate_degrees(), 90);
    assert_eq!(mk(90.0).autorotate_degrees(), 270);
    assert_eq!(mk(180.0).autorotate_degrees(), 180);
    assert_eq!(mk(-180.0).autorotate_degrees(), 180);
    assert_eq!(print_fps(30000.0 / 1001.0), "29.97");
    assert_eq!(print_fps(30.0), "30");
    assert_eq!(print_fps(1000.0), "1k");
    assert_eq!(print_fps(0.001), "0.0010");
}

// ------------------------------------------------------------------------------------------
// trim and join: byte comparisons
// ------------------------------------------------------------------------------------------

/// framecrc of every stream of a file (stream copy), for explaining differences.
fn framecrc(ff: &Path, f: &Path) -> String {
    run(ff, &["-v", "error", "-i", p(f), "-map", "0", "-c", "copy", "-f", "framecrc", "-"]).lines().filter(|l| !l.starts_with('#')).collect::<Vec<_>>().join("\n")
}

/// Compares our output with ffmpeg's; None when byte-identical, else a description.
fn compare(ff: &Path, ours: &Path, theirs: &Path) -> Option<String> {
    let a = std::fs::read(ours).unwrap();
    let b = std::fs::read(theirs).unwrap();
    if a == b {
        return None;
    }
    // CAPTARE_REMUX_KEEP=<dir> keeps the differing pair for a closer look
    if let Some(keep) = std::env::var_os("CAPTARE_REMUX_KEEP") {
        let keep = PathBuf::from(keep);
        let _ = std::fs::copy(ours, keep.join(ours.file_name().unwrap()));
        let _ = std::fs::copy(theirs, keep.join(theirs.file_name().unwrap()));
    }
    let frames_same = framecrc(ff, ours) == framecrc(ff, theirs);
    let ext = ours.extension().unwrap().to_string_lossy().to_string();
    let detail = if matches!(ext.as_str(), "mp4" | "mov" | "m4v" | "3gp") {
        box_diff(&a, &b).into_iter().take(6).collect::<Vec<_>>().join("\n    ")
    } else {
        let at = a.iter().zip(&b).position(|(x, y)| x != y).unwrap_or(a.len().min(b.len()));
        format!("first difference at byte {at} (sizes {} / {})", a.len(), b.len())
    };
    Some(format!("framecrc {}; {detail}", if frames_same { "identical" } else { "DIFFERENT" }))
}

fn ffmpeg_trim(ff: &Path, input: &Path, out: &Path, s: f64, e: f64) {
    let (s, e) = (format!("{s:.3}"), format!("{e:.3}"));
    run(ff, &["-v", "error", "-ss", &s, "-to", &e, "-i", p(input), "-map", "0", "-c", "copy", "-avoid_negative_ts", "make_zero", "-fflags", "+bitexact", p(out)]);
}

fn trim_case(ff: &Path, d: &Path, input: &Path, ext: &str, s: f64, e: f64) -> Option<String> {
    let stem = format!("{}-{s}-{e}", input.file_stem().unwrap().to_string_lossy());
    let ours = d.join(format!("{stem}.ours.{ext}"));
    let theirs = d.join(format!("{stem}.ff.{ext}"));
    ffmpeg_trim(ff, input, &theirs, s, e);
    if let Err(err) = trim_with(input, &ours, s, e, &cancel(), &|_| {}, &bitexact()) {
        return Some(format!("{stem}.{ext}: our trim failed: {err:#}"));
    }
    let r = compare(ff, &ours, &theirs).map(|m| format!("{stem}.{ext}: {m}"));
    if r.is_none() {
        eprintln!("trim {stem}.{ext}: identical");
        let _ = std::fs::remove_file(&ours);
        let _ = std::fs::remove_file(&theirs);
    }
    r
}

/// Ranges: start 0, on a keyframe (1.0 = frame 30), off keyframes, end past the end, end
/// before the first keyframe after the start.
const RANGES: &[(f64, f64)] = &[(0.0, 1.5), (1.0, 2.0), (0.4, 1.7), (1.37, 9.0), (2.2, 2.6), (0.0, 30.0), (0.517, 0.8), (2.9, 3.5), (0.0333, 0.0667)];

fn trims(files: &[&str], ext_of: impl Fn(&str) -> String) {
    let Some(ff) = ffmpeg() else { return };
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    let mut bad = Vec::new();
    for name in files {
        let input = if name.starts_with("pipe") {
            make_piped(&ff, d, name, &["-c:v", "libx264", "-preset", "veryfast", "-bf", "2", "-pix_fmt", "yuv420p"], &["-c:a", "libopus"])
        } else {
            make(&ff, d, name)
        };
        for &(s, e) in RANGES {
            if let Some(m) = trim_case(&ff, d, &input, &ext_of(name), s, e) {
                bad.push(m);
            }
        }
    }
    assert!(bad.is_empty(), "trims differ:\n{}", bad.join("\n"));
}

fn ext(name: &str) -> String {
    name.rsplit('.').next().unwrap().to_string()
}

/// Trims of files that hide pictures already: nothing hidden comes back.
#[test]
fn remux_trim_of_cut_files_matches_ffmpeg() {
    trims(&["cut.mp4", "trimmed.mp4", "parts.mp4", "joined.mp4"], ext);
}

#[test]
fn remux_trim_av1_and_vp9_in_mp4_matches_ffmpeg() {
    trims(&["av1.mp4", "vp9.mp4"], ext);
}

#[test]
fn remux_trim_mp4_matches_ffmpeg() {
    trims(&["h264.mp4", "ntsc.mp4", "hevc.mp4", "audio.m4a", "video.mp4", "rot90.mp4", "rotphone.mp4", "cut.mp4", "clip.3gp", "clip.m4v"], ext);
}

/// The Matroska writer has no Projection: a rotated MKV comes out unrotated, with ffmpeg's
/// packets.
#[test]
fn remux_trim_rotated_mkv_keeps_ffmpegs_packets() {
    let Some(ff) = ffmpeg() else { return };
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    let input = make(&ff, d, "rot90.mkv");
    assert_eq!(probe(&input).unwrap().rotation, 90.0);
    for &(s, e) in RANGES {
        let ours = d.join(format!("rot-{s}-{e}.ours.mkv"));
        let theirs = d.join(format!("rot-{s}-{e}.ff.mkv"));
        ffmpeg_trim(&ff, &input, &theirs, s, e);
        trim_with(&input, &ours, s, e, &cancel(), &|_| {}, &bitexact()).unwrap();
        assert_eq!(framecrc(&ff, &ours), framecrc(&ff, &theirs), "rotated mkv {s}-{e}");
    }
}

/// .mov is written in MP4 mode (ffmpeg uses its QuickTime mode): the packets must still be
/// the same.
#[test]
fn remux_trim_mov_keeps_ffmpegs_packets() {
    let Some(ff) = ffmpeg() else { return };
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    let input = make(&ff, d, "h264.mov");
    for &(s, e) in RANGES {
        let ours = d.join(format!("mov-{s}-{e}.ours.mov"));
        let theirs = d.join(format!("mov-{s}-{e}.ff.mov"));
        ffmpeg_trim(&ff, &input, &theirs, s, e);
        trim_with(&input, &ours, s, e, &cancel(), &|_| {}, &bitexact()).unwrap();
        assert_eq!(framecrc(&ff, &ours), framecrc(&ff, &theirs), "mov {s}-{e}");
    }
}

#[test]
fn remux_trim_mkv_matches_ffmpeg() {
    trims(&["h264.mkv", "hevc.mkv", "opus.mkv", "vp9.webm", "video.webm", "audio.mka", "pipe-x264.mkv"], ext);
}

fn ffmpeg_join(ff: &Path, d: &Path, parts: &[PathBuf], out: &Path) {
    let list = d.join("list.txt");
    let text: String = parts.iter().map(|p| format!("file '{}'\n", p.to_string_lossy().replace('\\', "/").replace('\'', "'\\''"))).collect();
    std::fs::write(&list, text).unwrap();
    let mut args = vec!["-v", "error", "-f", "concat", "-safe", "0", "-i", p(&list), "-c", "copy"];
    if out.extension().is_some_and(|e| e == "mp4") {
        args.extend(["-movflags", "+faststart"]);
    }
    args.extend(["-fflags", "+bitexact", p(out)]);
    run(ff, &args);
}

#[test]
fn remux_join_matches_ffmpeg() {
    let Some(ff) = ffmpeg() else { return };
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    let sets: Vec<(&str, Vec<&str>)> = vec![
        ("mp4", vec!["h264.mp4"]),
        ("mp4", vec!["h264.mp4", "h264b.mp4"]),
        ("mp4", vec!["h264.mp4", "h264b.mp4", "h264c.mp4"]),
        ("mkv", vec!["opus.mkv"]),
        ("mkv", vec!["opus.mkv", "opusb.mkv"]),
        ("mkv", vec!["h264.mkv", "aacb.mkv"]),
        ("webm", vec!["vp9.webm"]),
        ("webm", vec!["vp9.webm", "vp9b.webm", "vp9.webm"]),
        ("mp4", vec!["hevc.mp4", "hevc.mp4"]),
        ("mp4", vec!["ntsc.mp4", "h264.mp4"]),
        ("m4a", vec!["audio.m4a", "audio.m4a"]),
        ("mp4", vec!["video.mp4", "video.mp4", "video.mp4"]),
        ("webm", vec!["video.webm", "video.webm"]),
        // cut files: what they hide stays hidden, or comes back, as with FFmpeg
        ("mp4", vec!["cut.mp4", "trimmed.mp4"]),
        ("mp4", vec!["trimmed.mp4", "h264.mp4", "cut.mp4"]),
        ("mp4", vec!["parts.mp4", "cut.mp4"]),
        ("mp4", vec!["av1.mp4", "av1.mp4"]),
        ("mp4", vec!["vp9.mp4", "vp9.mp4"]),
        ("mkv", vec!["audio.mka", "audio.mka"]),
        // parts without a duration in the header (written to a pipe)
        ("mkv", vec!["pipe-x264.mkv", "pipe-x264.mkv"]),
    ];
    let mut bad = Vec::new();
    for (i, (ext, names)) in sets.iter().enumerate() {
        let parts: Vec<PathBuf> = names
            .iter()
            .map(|n| {
                if n.starts_with("pipe") {
                    let out = d.join(n);
                    if out.exists() { out } else { make_piped(&ff, d, n, &["-c:v", "libx264", "-preset", "veryfast", "-bf", "2", "-pix_fmt", "yuv420p"], &["-c:a", "libopus"]) }
                } else {
                    make(&ff, d, n)
                }
            })
            .collect();
        let ours = d.join(format!("join{i}.ours.{ext}"));
        let theirs = d.join(format!("join{i}.ff.{ext}"));
        ffmpeg_join(&ff, d, &parts, &theirs);
        if let Err(e) = join_with(&parts, &ours, &cancel(), &|_| {}, &bitexact()) {
            bad.push(format!("join {names:?} -> {ext}: failed: {e:#}"));
            continue;
        }
        match compare(&ff, &ours, &theirs) {
            Some(m) => bad.push(format!("join {names:?} -> {ext}: {m}")),
            None => eprintln!("join {names:?} -> {ext}: identical"),
        }
    }
    assert!(bad.is_empty(), "joins differ:\n{}", bad.join("\n"));
}

// ------------------------------------------------------------------------------------------
// playable, damaged files, cancellation
// ------------------------------------------------------------------------------------------

fn ffmpeg_playable(ff: &Path, f: &Path) -> bool {
    Command::new(ff)
        .args(["-hide_banner", "-loglevel", "error", "-nostdin", "-i", p(f), "-map", "0:v:0", "-c", "copy", "-frames:v", "1", "-f", "null", "-"])
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

#[test]
fn remux_playable_matches_ffmpeg() {
    let Some(ff) = ffmpeg() else { return };
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    let mut files = Vec::new();
    for name in ["h264.mp4", "h264.mkv", "vp9.webm", "audio.m4a", "audio.mka", "video.mp4"] {
        files.push(make(&ff, d, name));
    }
    files.push(make_piped(&ff, d, "pipe-mpeg4.mkv", &["-c:v", "mpeg4"], &[]));
    // truncated and damaged copies
    let mut damaged = Vec::new();
    for f in files.clone() {
        let data = std::fs::read(&f).unwrap();
        let stem = f.file_name().unwrap().to_string_lossy().into_owned();
        for (i, cut) in [100usize, 3000, data.len() / 2, data.len() - 10].into_iter().enumerate() {
            let t = d.join(format!("cut{i}-{stem}"));
            std::fs::write(&t, &data[..cut.min(data.len())]).unwrap();
            damaged.push(t);
        }
        let mut z = data.clone();
        let mid = z.len() / 3;
        for b in &mut z[mid..mid + 2000] {
            *b = 0x5a;
        }
        let t = d.join(format!("junk-{stem}"));
        std::fs::write(&t, z).unwrap();
        damaged.push(t);
    }
    let empty = d.join("empty.mp4");
    std::fs::write(&empty, b"").unwrap();
    damaged.push(empty);
    let text = d.join("text.mkv");
    std::fs::write(&text, b"not a video at all").unwrap();
    damaged.push(text);
    let mut bad = Vec::new();
    for f in files.iter().chain(&damaged) {
        let want = ffmpeg_playable(&ff, f);
        let got = playable(f);
        if got.is_ok() != want {
            bad.push(format!("{}: ours {:?} ffmpeg {want}", f.file_name().unwrap().to_string_lossy(), got.as_ref().map_err(|e| format!("{e:#}"))));
        }
        // nothing may panic on damaged input
        let _ = probe(f);
        let _ = contents(f, true, &cancel());
        let out = d.join("damaged-out.mkv");
        let _ = trim(f, &out, 0.5, 1.5, &cancel());
        let _ = std::fs::remove_file(&out);
    }
    assert!(bad.is_empty(), "playable verdicts differ:\n{}", bad.join("\n"));
}

#[test]
fn remux_contents_counts_frames_like_ffmpeg() {
    let Some(ff) = ffmpeg() else { return };
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    for name in ["h264.mp4", "vp9.webm", "cut.mp4"] {
        let f = make(&ff, d, name);
        let o = Command::new(&ff).args(["-hide_banner", "-nostdin", "-i", p(&f), "-map", "0:v:0", "-c", "copy", "-f", "null", "-"]).output().unwrap();
        let text = String::from_utf8_lossy(&o.stderr);
        let frames: u64 = text.rsplit("frame=").next().unwrap().split_whitespace().next().unwrap().parse().unwrap();
        let c = contents(&f, true, &cancel()).unwrap();
        assert_eq!(c.video_frames, Some(frames), "{name}");
    }
}

#[test]
fn remux_cancel_and_bad_ranges() {
    let Some(ff) = ffmpeg() else { return };
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    let f = make(&ff, d, "h264.mp4");
    let out = d.join("x.mp4");
    let stop = AtomicBool::new(true);
    assert!(trim(&f, &out, 0.0, 2.0, &stop).is_err());
    assert!(!out.exists(), "a cancelled trim leaves no file");
    assert!(join(&[f.clone(), f.clone()], &out, &stop).is_err());
    assert!(!out.exists());
    assert!(trim(&f, &out, 2.0, 1.0, &cancel()).is_err());
    assert!(trim(&f, &f, 0.0, 1.0, &cancel()).is_err());
    assert!(trim(&f, &d.join("x.avi"), 0.0, 1.0, &cancel()).is_err());
    let seen = std::sync::Mutex::new(Vec::new());
    trim_with_progress(&f, &out, 0.0, 2.5, &cancel(), &|v| seen.lock().unwrap().push(v)).unwrap();
    assert_eq!(seen.lock().unwrap().last(), Some(&1.0));
}
