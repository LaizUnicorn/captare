//! Tests for soundmux.rs: the reference ffmpeg runs wasapi.rs's command (with
//! `-fflags +bitexact`) on inputs it makes at test time, and the outputs are compared: the
//! copied video packet by packet (framemd5), the sound packets' timing, the container
//! durations, the sound decoded by ffmpeg (sample counts exact, SNR / largest difference
//! printed: the AAC encoder port is not bit-exact), and the converters the format
//! negotiation inserts (ffmpeg's verbose log).
//!
//! Rust port of FFmpeg (LGPL-2.1-or-later), see NOTICE.

use super::*;
use crate::demux::mp4::tests::{ffmpeg, p, run as ff_run};
use std::process::Command;

fn bitexact() -> MuxOptions {
    MuxOptions { bitexact: true, ..Default::default() }
}

fn no_cancel() -> AtomicBool {
    AtomicBool::new(false)
}

/// A test video, made once into `dir`.
fn video(ff: &Path, dir: &Path, name: &str) -> PathBuf {
    let out = dir.join(name);
    if out.exists() {
        return out;
    }
    let src = "testsrc=size=320x240:rate=30:duration=3";
    let x264 = ["-c:v", "libx264", "-preset", "veryfast", "-bf", "3", "-g", "30", "-pix_fmt", "yuv420p"];
    let mut a: Vec<&str> = vec!["-f", "lavfi", "-i", src];
    match name {
        "h264.mp4" | "h264.mkv" => a.extend(x264),
        "hevc.mp4" => a.extend(["-c:v", "libx265", "-preset", "ultrafast", "-x265-params", "log-level=error:bframes=2:keyint=30", "-tag:v", "hvc1", "-pix_fmt", "yuv420p"]),
        "vp9.webm" => a.extend(["-c:v", "libvpx-vp9", "-deadline", "realtime", "-cpu-used", "8", "-g", "30", "-b:v", "300k"]),
        _ => panic!("no recipe for {name}"),
    }
    a.push(p(&out));
    ff_run(ff, &a);
    out
}

/// A raw sound track: a different tone with a slow swell on every channel (a different set
/// per track), `secs` seconds, in FFmpeg's default layout for the channel count.
fn raw(ff: &Path, dir: &Path, format: SampleFormat, rate: u32, channels: u16, secs: f64, freq: u32) -> RawTrack {
    let out = dir.join(format!("{}_{rate}_{channels}_{secs}_{freq}.raw", format.name()));
    if !out.exists() {
        // the LFE channel gets a low tone (the AAC encoder band-limits LFE elements)
        let lfe = default_layout(channels as usize).and_then(|m| index_of(m, LFE)).filter(|_| channels > 2);
        let exprs: Vec<String> = (0..channels as u32)
            .map(|k| {
                let f = if Some(k as usize) == lfe { 60 + freq / 100 } else { freq + 97 * k };
                format!("0.4*sin(2*PI*{f}*t)*(0.6+0.4*sin(2*PI*{:.1}*t))", 0.7 + 0.3 * k as f64)
            })
            .collect();
        let src = format!("aevalsrc=exprs={}:s={rate}:d={secs}", exprs.join("|"));
        ff_run(ff, &["-f", "lavfi", "-i", &src, "-f", format.name(), p(&out)]);
    }
    RawTrack { path: out, format, rate, channels }
}

/// wasapi.rs's `mux` command line (plus `-fflags +bitexact`, and `-v verbose` to read the
/// filter graph); returns the log.
fn reference(ff: &Path, video: &Path, tracks: &[RawTrack], output: &Path, sound: Sound, faststart: bool) -> String {
    let mut a: Vec<String> = vec!["-hide_banner".into(), "-nostdin".into(), "-loglevel".into(), "verbose".into(), "-y".into(), "-i".into(), p(video).into()];
    for t in tracks {
        a.extend(["-f".into(), t.format.name().into(), "-ar".into(), t.rate.to_string(), "-ac".into(), t.channels.to_string(), "-i".into(), p(&t.path).into()]);
    }
    if tracks.len() > 1 {
        let inputs: String = (1..=tracks.len()).map(|i| format!("[{i}:a]")).collect();
        a.extend(["-filter_complex".into(), format!("{inputs}amix=inputs={}:duration=longest:normalize=0[a]", tracks.len()), "-map".into(), "0:v".into(), "-map".into(), "[a]".into()]);
    } else {
        a.extend(["-map".into(), "0:v".into(), "-map".into(), "1:a".into()]);
    }
    a.extend(["-c:v".into(), "copy".into()]);
    let ext = output.extension().unwrap().to_string_lossy().to_string();
    match sound {
        Sound::Opus128k => a.extend(["-c:a".into(), "libopus".into(), "-b:a".into(), "128k".into()]),
        Sound::Aac160k => a.extend(["-c:a".into(), "aac".into(), "-b:a".into(), "160k".into()]),
    }
    if faststart {
        a.extend(["-movflags".into(), "+faststart".into()]);
    }
    let f = match ext.as_str() {
        "webm" => "webm",
        "mkv" => "matroska",
        _ => "mp4",
    };
    a.extend(["-f".into(), f.into(), "-fflags".into(), "+bitexact".into(), "-shortest".into(), p(output).into()]);
    let o = Command::new(ff).args(&a).output().expect("running ffmpeg");
    assert!(o.status.success(), "ffmpeg {a:?} failed: {}", String::from_utf8_lossy(&o.stderr));
    String::from_utf8_lossy(&o.stderr).into_owned()
}

/// The converters ffmpeg inserted, from its verbose log ("ch:1 chl:mono fmt:s32 r:48000Hz ->
/// ch:1 chl:mono fmt:flt r:48000Hz"), as "fmt/rate/ch>fmt/rate/ch", sorted.
fn ref_converters(log: &str) -> Vec<String> {
    let mut v = Vec::new();
    for l in log.lines().filter(|l| l.contains("auto_aresample") && l.contains("->")) {
        let side = |s: &str| {
            let get = |k: &str| s.split_whitespace().find_map(|w| w.strip_prefix(k)).unwrap_or("?").trim_end_matches("Hz").to_string();
            format!("{}/{}/{}", get("fmt:"), get("r:"), get("ch:"))
        };
        let (a, b) = l.split_once("->").unwrap();
        let a = &a[a.find("ch:").unwrap_or(0)..];
        v.push(format!("{}>{}", side(a), side(b)));
    }
    v.sort();
    v
}

fn fmt_name(f: i32) -> &'static str {
    ["u8", "s16", "s32", "flt", "dbl", "u8p", "s16p", "s32p", "fltp", "dblp", "s64", "s64p"].get(f as usize).copied().unwrap_or("none")
}

fn plan_converters(plan: &Plan) -> Vec<String> {
    let s = |f: &AudioFmt| format!("{}/{}/{}", fmt_name(f.format), f.rate, f.channels);
    let mut v: Vec<String> = plan.inputs.iter().flatten().chain(plan.post.iter()).map(|(a, b)| format!("{}>{}", s(a), s(b))).collect();
    v.sort();
    v
}

type Line = (i64, i64, i64, usize, String);

/// framemd5 / framecrc lines of one kind of stream (`v` or `a`): (dts, pts, duration, size,
/// hash), stream index dropped.
fn packets(ff: &Path, file: &Path, kind: &str, md5: bool) -> Vec<Line> {
    let map = format!("0:{kind}");
    ff_run(ff, &["-v", "error", "-i", p(file), "-map", &map, "-c", "copy", "-f", if md5 { "framemd5" } else { "framecrc" }, "-"])
        .lines()
        .filter(|l| !l.starts_with('#') && !l.trim().is_empty())
        .map(|l| {
            let f: Vec<&str> = l.split(',').map(|x| x.trim()).collect();
            (f[1].parse().unwrap(), f[2].parse().unwrap(), f[3].parse().unwrap(), f[4].parse().unwrap(), f[5..].join(","))
        })
        .collect()
}

/// The time bases framecrc printed for each stream ("#tb 0: 1/1000").
fn time_bases(ff: &Path, file: &Path) -> Vec<String> {
    ff_run(ff, &["-v", "error", "-i", p(file), "-c", "copy", "-f", "framecrc", "-"]).lines().filter(|l| l.starts_with("#tb")).map(|l| l.to_string()).collect()
}

/// ffmpeg's summary: the Duration line and the stream lines (bit rates dropped).
fn summary(ff: &Path, file: &Path) -> (String, Vec<String>) {
    let o = Command::new(ff).args(["-hide_banner", "-nostdin", "-i", p(file)]).output().unwrap();
    let e = String::from_utf8_lossy(&o.stderr).into_owned();
    let dur = e.lines().find(|l| l.trim_start().starts_with("Duration:")).map(|l| l.trim().split(',').next().unwrap_or("").to_string()).unwrap_or_default();
    let streams = e
        .lines()
        .filter(|l| l.trim_start().starts_with("Stream #"))
        .map(|l| l.split(", ").filter(|x| !x.contains("kb/s")).collect::<Vec<_>>().join(", ").trim().to_string())
        .collect();
    (dur, streams)
}

/// The sound decoded by ffmpeg, as float (all channels interleaved).
fn decoded(ff: &Path, file: &Path) -> Vec<f32> {
    let o = Command::new(ff).args(["-hide_banner", "-nostdin", "-v", "error", "-i", p(file), "-map", "0:a", "-f", "f32le", "-"]).output().unwrap();
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    o.stdout.as_chunks::<4>().0.iter().map(|b| f32::from_le_bytes(*b)).collect()
}

struct Case<'a> {
    name: &'a str,
    video: &'a str,
    out_ext: &'a str,
    tracks: Vec<(SampleFormat, u32, u16, f64)>,
    sound: Sound,
    faststart: bool,
    /// The sound packets are expected to be byte-identical (libopus on float input, up to
    /// 2 channels out).
    identical_sound: bool,
}

/// Runs one case both ways and compares; prints the table row.
fn check(ff: &Path, dir: &Path, c: &Case) {
    // Opus comes from captare-codecs, only in the program's build (`--features worker`).
    if cfg!(not(feature = "worker")) && c.sound == Sound::Opus128k {
        eprintln!("{}: skipped, Opus needs --features worker", c.name);
        return;
    }
    let v = video(ff, dir, c.video);
    let freqs = [440, 660, 330];
    let tracks: Vec<RawTrack> = c.tracks.iter().enumerate().map(|(i, &(f, r, ch, s))| raw(ff, dir, f, r, ch, s, freqs[i % 3])).collect();
    let ours = dir.join(format!("{}_ours.{}", c.name, c.out_ext));
    let theirs = dir.join(format!("{}_ref.{}", c.name, c.out_ext));
    let log = reference(ff, &v, &tracks, &theirs, c.sound, c.faststart);
    mux_sound_with(&v, &tracks, &ours, c.sound, c.faststart, &no_cancel(), &bitexact()).unwrap_or_else(|e| panic!("{}: {e:#}", c.name));
    keep(c.name, &ours, &theirs);

    // the converters the negotiation inserts
    let fmts: Vec<(i32, u32, usize)> = tracks.iter().map(|t| (t.format.decoded(), t.rate, t.channels as usize)).collect();
    let plan = negotiate(&fmts, c.sound).unwrap();
    assert_eq!(plan_converters(&plan), ref_converters(&log), "{}: inserted converters differ", c.name);

    // the copied video: identical packets
    let (vo, vr) = (packets(ff, &ours, "v", true), packets(ff, &theirs, "v", true));
    assert_eq!(vo, vr, "{}: video packets differ", c.name);
    // the sound packets: count and timing (sizes and contents only when identical)
    let (ao, ar) = (packets(ff, &ours, "a", false), packets(ff, &theirs, "a", false));
    let timing = |v: &[Line]| v.iter().map(|x| (x.0, x.1, x.2)).collect::<Vec<_>>();
    assert_eq!(timing(&ao), timing(&ar), "{}: sound packet timing differs", c.name);
    let same_bytes = ao == ar;
    // libopus multistream (more than 2 channels) differs between the libopus we build and
    // the reference's (see codec-audio-webp.md): byte equality only up to stereo
    if c.identical_sound && plan.encoder.channels <= 2 {
        assert!(same_bytes, "{}: sound packets differ", c.name);
    }
    assert_eq!(time_bases(ff, &ours), time_bases(ff, &theirs), "{}: time bases differ", c.name);
    // container duration and stream summaries
    let (so, sr) = (summary(ff, &ours), summary(ff, &theirs));
    assert_eq!(so, sr, "{}: ffmpeg's summaries differ", c.name);
    // the sound as decoded
    let (dout, mut dref) = (decoded(ff, &ours), decoded(ff, &theirs));
    // FFmpeg's 5.0 / 6.1 Opus files decode with channels on other speakers (slot s holds track
    // channel REF[s]); ours decode in place (opus_input_order): line FFmpeg's up with ours
    let refmap: &[usize] = match (c.sound, plan.encoder.channels) {
        (Sound::Opus128k, 5) => &[0, 1, 3, 4, 2],
        (Sound::Opus128k, 7) => &[0, 1, 5, 3, 2, 4, 6],
        _ => &[],
    };
    if !refmap.is_empty() {
        let n = refmap.len();
        for f in dref.chunks_exact_mut(n) {
            let old = f.to_vec();
            for (s, &k) in refmap.iter().enumerate() {
                f[k] = old[s];
            }
        }
    }
    assert_eq!(dout.len(), dref.len(), "{}: decoded sample counts differ", c.name);
    let (mut sig, mut noise, mut maxd) = (0f64, 0f64, 0f32);
    for (a, b) in dout.iter().zip(&dref) {
        sig += (*b as f64).powi(2);
        noise += ((*a - *b) as f64).powi(2);
        maxd = maxd.max((a - b).abs());
    }
    let snr = if noise == 0.0 { f64::INFINITY } else { 10.0 * (sig / noise).log10() };
    // one f32 track: both decodes against the track itself (the encoders' quality), overall
    // and per channel (FFmpeg's misplaced Opus 5.0 / 6.1 channels already moved back above;
    // AAC 6.1 left out: its PCE layout decodes in another order in both files)
    if let [t] = tracks.as_slice()
        && t.format == SampleFormat::F32
        && t.rate == plan.encoder.rate
        && !(c.sound == Sound::Aac160k && t.channels == 7)
    {
        let src: Vec<f32> = std::fs::read(&t.path).unwrap().as_chunks::<4>().0.iter().map(|b| f32::from_le_bytes(*b)).collect();
        let n = t.channels as usize;
        let vs = |d: &[f32], k: Option<usize>| {
            let (mut sg, mut ns) = (0f64, 0f64);
            for (i, (a, b)) in d.iter().zip(&src).enumerate() {
                if k.is_some_and(|k| i % n != k) {
                    continue;
                }
                sg += (*b as f64).powi(2);
                ns += ((*a - *b) as f64).powi(2);
            }
            10.0 * (sg / ns.max(1e-30)).log10()
        };
        eprintln!("ROW | {} | SNR vs the track: ours {:.2} dB, ffmpeg {:.2} dB |", c.name, vs(&dout, None), vs(&dref, None));
        if n > 2 {
            let per = |d: &[f32]| (0..n).map(|k| format!("{:.1}", vs(d, Some(k)))).collect::<Vec<_>>().join(" ");
            eprintln!("ROW | {} | per-channel SNR vs the track: ours {} / ffmpeg {} |", c.name, per(&dout), per(&dref));
        }
    }
    let channels = summary(ff, &theirs).1.iter().find(|l| l.contains("Audio:")).map(|l| l.to_string()).unwrap_or_default();
    let nch = ["mono", "stereo", "2.1", "4.0", "5.0", "5.1", "6.1", "7.1"].iter().position(|n| channels.contains(&format!(" Hz, {n},"))).map(|i| i + 1).unwrap_or(1);
    if nch > 2 {
        let per: Vec<String> = (0..nch)
            .map(|k| {
                let (mut sg, mut ns) = (0f64, 0f64);
                for (a, b) in dout.iter().skip(k).step_by(nch).zip(dref.iter().skip(k).step_by(nch)) {
                    sg += (*b as f64).powi(2);
                    ns += ((*a - *b) as f64).powi(2);
                }
                format!("{:.1}", 10.0 * (sg / ns.max(1e-30)).log10())
            })
            .collect();
        eprintln!("ROW | {} | per-channel SNR dB: {} |", c.name, per.join(" "));
    }
    // the start of picture and sound
    let first = |v: &[Line]| v.iter().map(|x| x.1).min();
    assert_eq!((first(&vo), first(&ao)), (first(&vr), first(&ar)), "{}: start times differ", c.name);
    eprintln!(
        "ROW | {} | {} | {} v / {} a | first a pts {:?}, last {} | {} | {} | SNR {:.1} dB, max diff {:.5} | sound bytes {} |",
        c.name,
        plan_converters(&plan).join(" "),
        vo.len(),
        ao.len(),
        first(&ao),
        ao.last().map(|x| x.1).unwrap_or(0),
        so.0,
        dout.len(),
        snr,
        maxd,
        if same_bytes { "identical" } else { "differ" }
    );
    assert!(snr > 20.0, "{}: decoded sound too far from ffmpeg's: SNR {snr:.1} dB", c.name);
    // with the same sound packets the whole file is expected to be ffmpeg's, byte for byte
    let same_file = std::fs::read(&ours).unwrap() == std::fs::read(&theirs).unwrap();
    eprintln!("ROW | {} | whole file identical: {same_file} |", c.name);
    if c.out_ext == "mp4" && !same_file {
        let diffs = crate::demux::mp4::tests::box_diff(&std::fs::read(&ours).unwrap(), &std::fs::read(&theirs).unwrap());
        // the AAC payloads differ in size: only the boxes that hold sizes, offsets and the
        // bit rates may differ
        let names: Vec<&str> = diffs.iter().map(|d| d.split(':').next().unwrap_or("")).collect();
        eprintln!("ROW | {} | differing boxes: {} |", c.name, names.join(" "));
        // 2.1 and 6.1 carry a PCE in the ASC whose comment is "Lavc" here and FFmpeg's
        // LIBAVCODEC_IDENT without -flags +bitexact (port-aac.md): mp4a's size follows esds
        let pce = matches!(plan.encoder.channels, 3 | 7);
        for (n, d) in names.iter().zip(&diffs) {
            assert!(["/mdat", "stco", "co64", "stsz", "/esds", "/btrt"].iter().any(|k| n.ends_with(k)) || (pce && n.ends_with("/mp4a")), "{}: box {n} differs: {d}", c.name);
        }
    }
    if same_bytes {
        assert!(same_file, "{}: same packets but the files differ", c.name);
    }
}

/// `CAPTARE_SOUNDMUX_KEEP=<dir>`: a copy of each pair, for inspection.
fn keep(name: &str, ours: &Path, theirs: &Path) {
    if let Some(d) = std::env::var_os("CAPTARE_SOUNDMUX_KEEP") {
        let d = PathBuf::from(d);
        let _ = std::fs::create_dir_all(&d);
        for f in [ours, theirs] {
            let _ = std::fs::copy(f, d.join(f.file_name().unwrap()));
        }
        let _ = name;
    }
}

fn temp() -> tempfile::TempDir {
    tempfile::Builder::new().prefix("soundmux").tempdir().unwrap()
}

#[test]
fn against_ffmpeg_mp4() {
    let Some(ff) = ffmpeg() else { return };
    let dir = temp();
    let d = dir.path();
    use SampleFormat::*;
    let cases = [
        // the usual case: system sound, f32 48 kHz stereo, longer than the video
        Case { name: "mp4_f32", video: "h264.mp4", out_ext: "mp4", tracks: vec![(F32, 48000, 2, 3.5)], sound: Sound::Aac160k, faststart: true, identical_sound: false },
        // system sound and microphone
        Case { name: "mp4_f32x2", video: "h264.mp4", out_ext: "mp4", tracks: vec![(F32, 48000, 2, 3.4), (F32, 48000, 2, 3.2)], sound: Sound::Aac160k, faststart: true, identical_sound: false },
        // s16 44.1 kHz, shorter than the video
        Case { name: "mp4_s16_44k", video: "h264.mp4", out_ext: "mp4", tracks: vec![(S16, 44100, 2, 2.5)], sound: Sound::Aac160k, faststart: true, identical_sound: false },
        // HEVC, sound shorter, no faststart
        Case { name: "hevc_f32", video: "hevc.mp4", out_ext: "mp4", tracks: vec![(F32, 48000, 2, 2.2)], sound: Sound::Aac160k, faststart: false, identical_sound: false },
        // a mono microphone first: ffmpeg mixes in mono
        Case { name: "mp4_mono_first", video: "h264.mp4", out_ext: "mp4", tracks: vec![(F32, 48000, 1, 3.3), (F32, 48000, 2, 3.4)], sound: Sound::Aac160k, faststart: true, identical_sound: false },
    ];
    for c in &cases {
        check(&ff, d, c);
    }
}

#[test]
fn against_ffmpeg_mkv() {
    let Some(ff) = ffmpeg() else { return };
    let dir = temp();
    let d = dir.path();
    use SampleFormat::*;
    let cases = [
        // s24 mono + f32 stereo: a mono float mix
        Case { name: "mkv_s24m_f32", video: "h264.mkv", out_ext: "mkv", tracks: vec![(S24, 48000, 1, 3.6), (F32, 48000, 2, 2.4)], sound: Sound::Aac160k, faststart: false, identical_sound: false },
        Case { name: "mkv_f32", video: "h264.mkv", out_ext: "mkv", tracks: vec![(F32, 48000, 2, 2.6)], sound: Sound::Aac160k, faststart: false, identical_sound: false },
        // s16 44.1 kHz + f32 48 kHz: resampled into a 48 kHz mix
        Case { name: "mkv_s16_44k_f32", video: "h264.mkv", out_ext: "mkv", tracks: vec![(S16, 44100, 2, 3.2), (F32, 48000, 2, 3.1)], sound: Sound::Aac160k, faststart: false, identical_sound: false },
        Case { name: "mkv_f64_s32", video: "h264.mkv", out_ext: "mkv", tracks: vec![(F64, 48000, 2, 3.3), (S32, 48000, 1, 3.4)], sound: Sound::Aac160k, faststart: false, identical_sound: false },
    ];
    for c in &cases {
        check(&ff, d, c);
    }
}

#[test]
fn against_ffmpeg_webm() {
    let Some(ff) = ffmpeg() else { return };
    let dir = temp();
    let d = dir.path();
    use SampleFormat::*;
    let cases = [
        Case { name: "webm_f32", video: "vp9.webm", out_ext: "webm", tracks: vec![(F32, 48000, 2, 3.5)], sound: Sound::Opus128k, faststart: false, identical_sound: true },
        Case { name: "webm_f32_short", video: "vp9.webm", out_ext: "webm", tracks: vec![(F32, 48000, 2, 2.3)], sound: Sound::Opus128k, faststart: false, identical_sound: true },
        Case { name: "webm_f32x2", video: "vp9.webm", out_ext: "webm", tracks: vec![(F32, 48000, 2, 3.4), (F32, 48000, 2, 2.9)], sound: Sound::Opus128k, faststart: false, identical_sound: true },
        // s16 44.1 kHz: resampled to 48 kHz, s16 into libopus
        Case { name: "webm_s16_44k", video: "vp9.webm", out_ext: "webm", tracks: vec![(S16, 44100, 2, 3.5)], sound: Sound::Opus128k, faststart: false, identical_sound: false },
        // three tracks: a mono double mix (dbl reaches amix unconverted)
        Case { name: "webm_3", video: "vp9.webm", out_ext: "webm", tracks: vec![(S24, 48000, 1, 3.0), (F32, 48000, 2, 3.5), (F64, 48000, 1, 2.0)], sound: Sound::Opus128k, faststart: false, identical_sound: false },
    ];
    for c in &cases {
        check(&ff, d, c);
    }
}

#[test]
fn against_ffmpeg_surround() {
    let Some(ff) = ffmpeg() else { return };
    let dir = temp();
    let d = dir.path();
    use SampleFormat::*;
    let cases = [
        // 5.1 and 7.1 devices alone
        Case { name: "mp4_6ch", video: "h264.mp4", out_ext: "mp4", tracks: vec![(F32, 48000, 6, 3.5)], sound: Sound::Aac160k, faststart: true, identical_sound: false },
        Case { name: "mp4_8ch", video: "h264.mp4", out_ext: "mp4", tracks: vec![(F32, 48000, 8, 2.6)], sound: Sound::Aac160k, faststart: true, identical_sound: false },
        Case { name: "webm_6ch", video: "vp9.webm", out_ext: "webm", tracks: vec![(F32, 48000, 6, 3.5)], sound: Sound::Opus128k, faststart: false, identical_sound: true },
        Case { name: "webm_8ch", video: "vp9.webm", out_ext: "webm", tracks: vec![(F32, 48000, 8, 2.7)], sound: Sound::Opus128k, faststart: false, identical_sound: true },
        // 2.1, 4.0, 5.0, 6.1 (PCE for 3 and 7)
        Case { name: "mp4_3ch", video: "h264.mp4", out_ext: "mp4", tracks: vec![(F32, 48000, 3, 3.5)], sound: Sound::Aac160k, faststart: true, identical_sound: false },
        Case { name: "mp4_4ch", video: "h264.mp4", out_ext: "mp4", tracks: vec![(F32, 48000, 4, 3.5)], sound: Sound::Aac160k, faststart: true, identical_sound: false },
        Case { name: "mkv_5ch", video: "h264.mkv", out_ext: "mkv", tracks: vec![(S16, 44100, 5, 3.5)], sound: Sound::Aac160k, faststart: false, identical_sound: false },
        Case { name: "mkv_7ch", video: "h264.mkv", out_ext: "mkv", tracks: vec![(F32, 48000, 7, 2.5)], sound: Sound::Aac160k, faststart: false, identical_sound: false },
        Case { name: "webm_5ch", video: "vp9.webm", out_ext: "webm", tracks: vec![(F32, 48000, 5, 3.5)], sound: Sound::Opus128k, faststart: false, identical_sound: true },
        Case { name: "webm_7ch", video: "vp9.webm", out_ext: "webm", tracks: vec![(F32, 48000, 7, 3.5)], sound: Sound::Opus128k, faststart: false, identical_sound: true },
        // the system sound (5.1) with a mono microphone: the mono track goes to the centre
        Case { name: "mkv_6ch_mono", video: "h264.mkv", out_ext: "mkv", tracks: vec![(F32, 48000, 6, 3.4), (F32, 48000, 1, 3.2)], sound: Sound::Aac160k, faststart: false, identical_sound: false },
        Case { name: "webm_6ch_mono", video: "vp9.webm", out_ext: "webm", tracks: vec![(F32, 48000, 6, 3.4), (F32, 48000, 1, 3.2)], sound: Sound::Opus128k, faststart: false, identical_sound: true },
        // a mono microphone first: 5.1 mixed down to mono (general sum)
        Case { name: "webm_mono_6ch", video: "vp9.webm", out_ext: "webm", tracks: vec![(F32, 48000, 1, 3.4), (F32, 48000, 6, 3.2)], sound: Sound::Opus128k, faststart: false, identical_sound: true },
        // stereo first: 5.1 (mix6to2) and 7.1 (mix8to2) mixed down to stereo
        Case { name: "webm_st_6ch", video: "vp9.webm", out_ext: "webm", tracks: vec![(F32, 48000, 2, 3.4), (F32, 48000, 6, 3.2)], sound: Sound::Opus128k, faststart: false, identical_sound: true },
        Case { name: "webm_st_8ch", video: "vp9.webm", out_ext: "webm", tracks: vec![(F32, 48000, 2, 3.4), (F32, 48000, 8, 3.2)], sound: Sound::Opus128k, faststart: false, identical_sound: true },
        // 7.1 first, 5.1 and stereo into it; 6.1 first with 4.0 (back centre into BC kept)
        Case { name: "webm_8ch_6ch_st", video: "vp9.webm", out_ext: "webm", tracks: vec![(F32, 48000, 8, 3.4), (F32, 48000, 6, 3.2), (F32, 48000, 2, 3.0)], sound: Sound::Opus128k, faststart: false, identical_sound: true },
        Case { name: "webm_7ch_4ch_s16", video: "vp9.webm", out_ext: "webm", tracks: vec![(F32, 48000, 7, 3.4), (F32, 48000, 4, 3.2), (S16, 48000, 3, 3.0)], sound: Sound::Opus128k, faststart: false, identical_sound: true },
        // a double mix: 5.1 f64 with a mono s24 microphone, 44.1 kHz stereo resampled
        Case { name: "mkv_6ch_f64_mix", video: "h264.mkv", out_ext: "mkv", tracks: vec![(F64, 48000, 6, 3.4), (S24, 48000, 1, 3.2), (S16, 44100, 2, 3.0)], sound: Sound::Aac160k, faststart: false, identical_sound: false },
    ];
    // every case runs; the failures are listed together
    let failed: Vec<&str> = cases.iter().filter(|c| std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| check(&ff, d, c))).is_err()).map(|c| c.name).collect();
    assert!(failed.is_empty(), "failed: {failed:?}");
}

/// libopus refuses FFmpeg's default 3- and 4-channel layouts (2.1, 4.0); so do we.
#[test]
fn opus_2_1_and_4_0_refused() {
    let Some(ff) = ffmpeg() else { return };
    let dir = temp();
    let d = dir.path();
    let v = video(&ff, d, "vp9.webm");
    for ch in [3u16, 4] {
        let t = raw(&ff, d, SampleFormat::F32, 48000, ch, 2.0, 440);
        let theirs = d.join(format!("ref{ch}.webm"));
        let a = ["-hide_banner", "-nostdin", "-v", "error", "-y", "-i", p(&v), "-f", "f32le", "-ar", "48000", "-ac", &ch.to_string(), "-i", p(&t.path), "-map", "0:v", "-map", "1:a", "-c:v", "copy", "-c:a", "libopus", "-b:a", "128k", "-f", "webm", "-shortest", p(&theirs)];
        let o = Command::new(&ff).args(a).output().unwrap();
        assert!(!o.status.success(), "ffmpeg took {ch} channels into libopus");
        let ours = d.join(format!("ours{ch}.webm"));
        let e = mux_sound(&v, &[t], &ours, Sound::Opus128k, false, false, &no_cancel()).unwrap_err();
        assert!(format!("{e:#}").contains("Invalid channel layout"), "{e:#}");
        assert!(!ours.exists());
    }
}

/// Every channel of our Opus files decodes on its own speaker (FFmpeg's 5.0 and 6.1 do not:
/// a deliberate fix), with the reference's native decoder and with libopus.
#[cfg(feature = "worker")]
#[test]
fn opus_channels_in_place() {
    assert_eq!(opus_input_order(5), vec![0, 1, 4, 2, 3]);
    assert_eq!(opus_input_order(7), vec![0, 1, 4, 3, 5, 2, 6]);
    for ch in [1, 2, 6, 8] {
        assert_eq!(opus_input_order(ch), (0..ch).collect::<Vec<_>>());
    }
    let Some(ff) = ffmpeg() else { return };
    let dir = temp();
    let d = dir.path();
    let v = video(&ff, d, "vp9.webm");
    for ch in [5u16, 6, 7, 8] {
        let t = raw(&ff, d, SampleFormat::F32, 48000, ch, 2.0, 440);
        let out = d.join(format!("place{ch}.webm"));
        mux_sound(&v, std::slice::from_ref(&t), &out, Sound::Opus128k, false, false, &no_cancel()).unwrap();
        let lfe = default_layout(ch as usize).and_then(|m| index_of(m, LFE));
        let want: Vec<i64> = (0..ch as i64).map(|k| if Some(k as usize) == lfe { 60 + 4 } else { 440 + 97 * k }).collect();
        for dec in [None, Some("libopus")] {
            let mut a = vec!["-hide_banner", "-nostdin", "-v", "error"];
            if let Some(c) = dec {
                a.extend(["-c:a", c]);
            }
            a.extend(["-i", p(&out), "-map", "0:a", "-f", "f32le", "-"]);
            let o = Command::new(&ff).args(&a).output().unwrap();
            assert!(o.status.success());
            let x: Vec<f32> = o.stdout.as_chunks::<4>().0.iter().map(|b| f32::from_le_bytes(*b)).collect();
            let n = ch as usize;
            // tone per channel: zero crossings over 1 s (from 0.5 s on) / 2
            let got: Vec<i64> = (0..n)
                .map(|k| {
                    let s: Vec<f32> = x.iter().skip(k).step_by(n).skip(24000).take(48000).copied().collect();
                    (s.windows(2).filter(|w| (w[0] < 0.0) != (w[1] < 0.0)).count() as i64 + 1) / 2
                })
                .collect();
            eprintln!("ROW | opus {ch} ch, decoder {} | tones per slot {got:?} (want {want:?}) |", dec.unwrap_or("native"));
            for (g, w) in got.iter().zip(&want) {
                assert!((g - w).abs() <= 3, "{ch} ch ({dec:?}): tones {got:?}, want {want:?}");
            }
        }
    }
}

/// The matrices against swresample's (printed by `-v debug`), and how they are applied.
#[test]
fn rematrix_matrices() {
    let s = std::f64::consts::FRAC_1_SQRT_2;
    let c = std::f32::consts::FRAC_1_SQRT_2 as f64;
    // mono -> 5.1: the centre
    let m = Matrix::new(1, 6, false).unwrap();
    assert_eq!(m.m, vec![vec![0.0], vec![0.0], vec![1.0], vec![0.0], vec![0.0], vec![0.0]]);
    assert!(!m.mixing());
    // 5.1(back) -> stereo: L = FL + clev FC + slev BL (mix6to2)
    let m = Matrix::new(6, 2, false).unwrap();
    assert_eq!(m.m[0], vec![1.0, 0.0, c, 0.0, c, 0.0]);
    assert_eq!(m.any, Some(6));
    // 5.1 -> mono: FC gets clev*sqrt(2), the fronts M_SQRT1_2, the backs slev*M_SQRT1_2
    let m = Matrix::new(6, 1, false).unwrap();
    assert_eq!(m.m[0], vec![s, s, c * 2f64.sqrt(), 0.0, c * s, c * s]);
    // stereo -> 2.1 only picks
    assert!(!Matrix::new(2, 3, false).unwrap().mixing());
    // into 16-bit output the rows are normalised to a sum of 1
    let m = Matrix::new(6, 1, true).unwrap();
    assert!((m.m[0].iter().map(|v| v.abs()).sum::<f64>() - 1.0).abs() < 1e-12);
}

/// The negotiation alone, for combinations whose choice depends on the track order.
#[test]
fn negotiation_choices() {
    use SampleFormat::*;
    let n = |t: &[(SampleFormat, u32, usize)], s: Sound| negotiate(&t.iter().map(|&(f, r, c)| (f.decoded(), r, c)).collect::<Vec<_>>(), s).unwrap();
    // one f32 track to AAC: flt -> fltp only
    let p = n(&[(F32, 48000, 2)], Sound::Aac160k);
    assert_eq!(p.encoder, AudioFmt { format: fmt::FLTP, rate: 48000, channels: 2 });
    assert!(p.inputs[0].is_empty() && p.mix.is_none() && p.post.len() == 1);
    // f32 straight into libopus
    let p = n(&[(F32, 48000, 2)], Sound::Opus128k);
    assert!(p.post.is_empty() && p.encoder.format == fmt::FLT);
    // s16 44.1 kHz into libopus: 48 kHz s16
    let p = n(&[(S16, 44100, 2)], Sound::Opus128k);
    assert_eq!(p.encoder, AudioFmt { format: fmt::S16, rate: 48000, channels: 2 });
    // the first track sets the mix's layout
    let p = n(&[(S24, 48000, 1), (F32, 48000, 2)], Sound::Aac160k);
    assert_eq!(p.mix, Some(AudioFmt { format: fmt::FLTP, rate: 48000, channels: 1 }));
    let p = n(&[(F32, 48000, 2), (S24, 48000, 1)], Sound::Aac160k);
    assert_eq!(p.mix.map(|m| m.channels), Some(2));
    // a double track reaching amix unconverted makes a double mix
    let p = n(&[(S24, 48000, 1), (F32, 48000, 2), (F64, 48000, 1)], Sound::Opus128k);
    assert_eq!(p.mix, Some(AudioFmt { format: fmt::DBL, rate: 48000, channels: 1 }));
    assert_eq!(p.encoder.format, fmt::FLT);
    // 44.1 + 48 kHz: the 48 kHz mix
    let p = n(&[(S16, 44100, 2), (F32, 48000, 2)], Sound::Aac160k);
    assert_eq!(p.mix.map(|m| m.rate), Some(48000));
}

#[test]
fn cancel_and_bad_tracks() {
    let Some(ff) = ffmpeg() else { return };
    let dir = temp();
    let d = dir.path();
    let v = video(&ff, d, "h264.mp4");
    let t = raw(&ff, d, SampleFormat::F32, 48000, 2, 3.0, 440);
    // cancelled: an error and no output
    let out = d.join("cancel.mp4");
    let stop = AtomicBool::new(true);
    assert!(mux_sound(&v, std::slice::from_ref(&t), &out, Sound::Aac160k, true, false, &stop).is_err());
    assert!(!out.exists());
    // a missing track: an error before anything is written, an existing file kept
    let out = d.join("missing.mp4");
    std::fs::write(&out, b"keep").unwrap();
    let missing = RawTrack { path: d.join("nope.raw"), ..t.clone() };
    assert!(mux_sound(&v, &[missing], &out, Sound::Aac160k, true, false, &no_cancel()).is_err());
    assert_eq!(std::fs::read(&out).unwrap(), b"keep");
    // no tracks, an unknown extension
    assert!(mux_sound(&v, &[], &d.join("none.mp4"), Sound::Aac160k, true, false, &no_cancel()).is_err());
    assert!(mux_sound(&v, std::slice::from_ref(&t), &d.join("x.avi"), Sound::Aac160k, true, false, &no_cancel()).is_err());
    // an empty track: ffmpeg succeeds and writes no packets at all (its sync queue never
    // learns where the sound is); the same here
    let empty = RawTrack { path: d.join("empty.raw"), ..t.clone() };
    std::fs::write(&empty.path, b"").unwrap();
    let (ours, theirs) = (d.join("empty_ours.mp4"), d.join("empty_ref.mp4"));
    reference(&ff, &v, std::slice::from_ref(&empty), &theirs, Sound::Aac160k, true);
    mux_sound_with(&v, std::slice::from_ref(&empty), &ours, Sound::Aac160k, true, &no_cancel(), &bitexact()).unwrap();
    let (a, b) = (std::fs::read(&ours).unwrap(), std::fs::read(&theirs).unwrap());
    eprintln!("ROW | empty track | ours {} bytes, ffmpeg {} bytes, identical {} |", a.len(), b.len(), a == b);
    assert_eq!(summary(&ff, &ours), summary(&ff, &theirs));
    assert!(summary(&ff, &ours).1.is_empty(), "no streams expected");
    // an empty track beside a real one: mixed as silence (amix ends it at once)
    let (ours, theirs) = (d.join("empty2_ours.mkv"), d.join("empty2_ref.mkv"));
    let vm = video(&ff, d, "h264.mkv");
    let two = [t.clone(), empty.clone()];
    reference(&ff, &vm, &two, &theirs, Sound::Aac160k, false);
    mux_sound_with(&vm, &two, &ours, Sound::Aac160k, false, &no_cancel(), &bitexact()).unwrap();
    assert_eq!(packets(&ff, &ours, "v", true), packets(&ff, &theirs, "v", true));
    let timing = |v: Vec<Line>| v.into_iter().map(|x| (x.0, x.1, x.2)).collect::<Vec<_>>();
    assert_eq!(timing(packets(&ff, &ours, "a", false)), timing(packets(&ff, &theirs, "a", false)));
}
