//! The converter against the reference ffmpeg running Captare's own command line on the
//! same inputs.
//!
//! Rust port of FFmpeg (LGPL-2.1-or-later), see NOTICE.

use super::*;
use crate::filter::reftool::{RefFfmpeg, edited, ffmpeg};

#[path = "convert_random.rs"]
mod random;

/// Captare's ffmpeg arguments for `o` (`build_convert_args` without the progress, protocol
/// and logging options), input and output included.
fn captare_args(input: &str, output: &str, o: &Options) -> Vec<String> {
    let q = o.quality.min(51);
    let mut a: Vec<String> = vec!["-v".into(), "error".into(), "-nostats".into()];
    if let Some(s) = o.start.filter(|s| *s > 0.0) {
        a.extend(["-ss".into(), format!("{s:.3}")]);
    }
    a.extend(["-i".into(), input.into()]);
    if let Some(e) = o.end {
        let start = o.start.unwrap_or(0.0).max(0.0);
        if e > start {
            a.extend(["-t".into(), format!("{:.3}", e - start)]);
        }
    }
    let mut vf: Vec<String> = Vec::new();
    if let Some(f) = o.fps.filter(|f| *f > 0 && *f <= 240) {
        vf.push(format!("fps={f}"));
    }
    let even = o.preset.even();
    match o.width.filter(|w| *w >= 16 && *w <= 16384) {
        Some(w) => vf.push(format!("scale={}:-2:flags=lanczos", if even { w & !1 } else { w })),
        None if even => vf.push("scale=trunc(iw/2)*2:trunc(ih/2)*2".into()),
        None => {}
    }
    let s = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<_>>();
    let vfa = |a: &mut Vec<String>, vf: &[String]| {
        if !vf.is_empty() {
            a.extend(["-vf".into(), vf.join(",")]);
        }
    };
    match o.preset {
        Preset::Mp4H264 | Preset::Mp4H265 => {
            let h265 = o.preset == Preset::Mp4H265;
            vfa(&mut a, &vf);
            a.extend(s(&["-c:v", if h265 { "libx265" } else { "libx264" }, "-preset", "medium", "-crf"]));
            a.push(q.to_string());
            a.extend(s(&["-pix_fmt", "yuv420p"]));
            if h265 {
                a.extend(s(&["-tag:v", "hvc1"]));
            }
            a.extend(s(&["-c:a", "aac", "-b:a", "160k", "-movflags", "+faststart"]));
        }
        Preset::WebmVp9 | Preset::WebmAv1 => {
            vfa(&mut a, &vf);
            if o.preset == Preset::WebmVp9 {
                a.extend(s(&["-c:v", "libvpx-vp9", "-b:v", "0", "-row-mt", "1", "-deadline", "good", "-cpu-used", "2", "-crf"]));
                a.push((q + 8).min(63).to_string());
            } else {
                a.extend(s(&["-c:v", "libsvtav1", "-preset", "8", "-crf"]));
                a.push((q + 10).min(63).to_string());
            }
            a.extend(s(&["-pix_fmt", "yuv420p", "-c:a", "libopus", "-b:a", "128k"]));
        }
        Preset::Gif => {
            let pre = if vf.is_empty() { String::new() } else { format!("{},", vf.join(",")) };
            a.extend(["-filter_complex".into(), format!("[0:v]{pre}split[a][b];[a]palettegen=stats_mode=diff[p];[b][p]paletteuse=dither=bayer:bayer_scale=5:diff_mode=rectangle")]);
            a.extend(s(&["-an", "-loop", "0", "-f", "gif"]));
        }
        Preset::Webp => {
            vfa(&mut a, &vf);
            let wq = (100.0 - q as f32 * 1.4).clamp(10.0, 100.0) as u32;
            a.extend(s(&["-an", "-c:v", "libwebp_anim", "-loop", "0", "-q:v"]));
            a.push(wq.to_string());
            a.extend(s(&["-f", "webp"]));
        }
        Preset::Apng => {
            vfa(&mut a, &vf);
            a.extend(s(&["-an", "-plays", "0", "-f", "apng"]));
        }
        Preset::Mp3 => a.extend(s(&["-vn", "-c:a", "libmp3lame", "-q:a", "2", "-f", "mp3"])),
        Preset::Opus => a.extend(s(&["-vn", "-c:a", "libopus", "-b:a", "128k", "-f", "opus"])),
        Preset::Wav => a.extend(s(&["-vn", "-c:a", "pcm_s16le", "-f", "wav"])),
    }
    a.push(output.into());
    a
}

fn run_ff(ff: &RefFfmpeg, args: &[String]) -> Vec<u8> {
    let a: Vec<&str> = args.iter().map(String::as_str).collect();
    ff.run(&a)
}

/// `-c copy -f framecrc` lines of one stream: (dts, pts, duration, size, crc).
fn packets(ff: &RefFfmpeg, file: &str, stream: &str) -> Vec<String> {
    let out = ff.run(&["-v", "error", "-i", file, "-map", stream, "-c", "copy", "-f", "framecrc", "-"]);
    String::from_utf8_lossy(&out).lines().filter(|l| !l.starts_with('#')).map(|l| l.split_once(',').map_or(l, |x| x.1).trim().to_string()).collect()
}

/// Decoded pictures as RGB24 (for PSNR) and their count.
fn pictures(ff: &RefFfmpeg, file: &str) -> Vec<u8> {
    ff.run(&["-v", "error", "-i", file, "-map", "0:v", "-f", "rawvideo", "-pix_fmt", "rgb24", "-"])
}

/// Decoded pictures' framemd5 lines (pts, duration, size, md5), the format being `fmt`.
fn picture_md5(ff: &RefFfmpeg, file: &str, fmt: &str) -> Vec<String> {
    let out = ff.run(&["-v", "error", "-i", file, "-map", "0:v", "-pix_fmt", fmt, "-f", "framemd5", "-"]);
    String::from_utf8_lossy(&out).lines().filter(|l| !l.starts_with('#')).map(|l| l.split_once(',').map_or(l, |x| x.1).trim().to_string()).collect()
}

/// Decoded sound, f32 interleaved (no conversion of rate or layout).
fn sound(ff: &RefFfmpeg, file: &str) -> Vec<f32> {
    let out = ff.run(&["-v", "error", "-i", file, "-map", "0:a", "-f", "f32le", "-"]);
    out.as_chunks::<4>().0.iter().map(|c| f32::from_le_bytes(*c)).collect()
}

fn psnr(a: &[u8], b: &[u8]) -> f64 {
    let n = a.len().min(b.len()).max(1);
    let se: f64 = a.iter().zip(b).map(|(x, y)| (*x as f64 - *y as f64).powi(2)).sum();
    if se == 0.0 { f64::INFINITY } else { 10.0 * (255.0f64.powi(2) * n as f64 / se).log10() }
}

/// SNR of `b` against `a` (dB), over the common length.
fn snr(a: &[f32], b: &[f32]) -> f64 {
    let (mut s, mut e) = (0f64, 0f64);
    for (x, y) in a.iter().zip(b) {
        s += (*x as f64).powi(2);
        e += (*x as f64 - *y as f64).powi(2);
    }
    if e == 0.0 { f64::INFINITY } else { 10.0 * (s / e).log10() }
}

/// The "Duration:" and "start:" ffmpeg prints for a file.
fn duration_line(ff: &RefFfmpeg, file: &str) -> String {
    let out = std::process::Command::new(std::env::var_os("CAPTARE_REF_FFMPEG").unwrap_or("ffmpeg".into())).args(["-hide_banner", "-i", file]).output().expect("ffmpeg");
    let _ = ff;
    String::from_utf8_lossy(&out.stderr).lines().find(|l| l.trim_start().starts_with("Duration:")).map(|l| l.trim().split(", bitrate").next().unwrap_or("").to_string()).unwrap_or_default()
}

/// The "Stream #..." lines ffmpeg prints for a file, bit rates left out: codec, pixel format,
/// size, SAR / DAR, frame rate, time base; sample rate, layout, sample format.
fn stream_lines(file: &str) -> Vec<String> {
    let out = std::process::Command::new(std::env::var_os("CAPTARE_REF_FFMPEG").unwrap_or("ffmpeg".into())).args(["-hide_banner", "-i", file]).output().expect("ffmpeg");
    String::from_utf8_lossy(&out.stderr)
        .lines()
        .filter(|l| l.trim_start().starts_with("Stream #"))
        .map(|l| l.replace(" (default)", "").split(", ").filter(|part| !part.ends_with(" kb/s")).collect::<Vec<_>>().join(", ").trim().to_string())
        .collect()
}

/// The video packets' data, read with Captare's own demuxer.
fn video_packets(file: &str) -> Vec<Vec<u8>> {
    let mut d = crate::demux::any::Demuxer::open(std::path::Path::new(file)).unwrap().unwrap();
    let video = d.tracks().iter().position(|t| matches!(t.kind, crate::TrackKind::Video { .. })).expect("a video track");
    let mut v = Vec::new();
    while let Some((p, _)) = d.next().unwrap() {
        if p.track == video {
            v.push(p.data);
        }
    }
    v
}

/// The video stream as an elementary stream (`-c copy -f h264|hevc|ivf`), so parameter sets
/// held in the container (avcC / hvcC) are compared too.
fn elementary(ff: &RefFfmpeg, file: &str, fmt: &str) -> Vec<u8> {
    ff.run(&["-v", "error", "-i", file, "-map", "0:v", "-c", "copy", "-f", fmt, "-"])
}

/// The test inputs, made with ffmpeg's lavfi sources.
fn inputs(ff: &RefFfmpeg) -> Vec<(&'static str, String)> {
    let make: [(&str, Vec<&str>); 10] = [
        // H.264 + AAC in MP4, B-frames.
        ("h264.mp4", vec!["-f", "lavfi", "-i", "testsrc2=size=320x240:rate=25:duration=4", "-f", "lavfi", "-i", "sine=frequency=440:sample_rate=44100:duration=4", "-c:v", "libx264", "-bf", "3", "-g", "12", "-pix_fmt", "yuv420p", "-c:a", "aac", "-b:a", "160k", "-ac", "2"]),
        // VP9 + Opus in WebM, odd size, NTSC rate.
        ("vp9.webm", vec!["-f", "lavfi", "-i", "testsrc2=size=320x180:rate=30000/1001:duration=3", "-f", "lavfi", "-i", "sine=frequency=300:sample_rate=48000:duration=3", "-vf", "scale=321:181,setsar=1", "-c:v", "libvpx-vp9", "-g", "15", "-pix_fmt", "yuv420p", "-b:v", "0", "-crf", "30", "-c:a", "libopus", "-b:a", "128k", "-ac", "2"]),
        // An animated GIF.
        ("anim.gif", vec!["-f", "lavfi", "-i", "testsrc2=size=160x120:rate=10:duration=2", "-vf", "scale=161:121", "-loop", "0"]),
        // Sound only.
        ("tone.wav", vec!["-f", "lavfi", "-i", "sine=frequency=500:sample_rate=44100:duration=3", "-ac", "2", "-c:a", "pcm_s16le"]),
        // Sound at a rate the Opus encoder runs below 48 kHz (24 kHz), mono.
        ("tone22.wav", vec!["-f", "lavfi", "-i", "sine=frequency=700:sample_rate=22050:duration=2.5", "-c:a", "pcm_s16le"]),
        // Non-square pixels (an anamorphic H.264 MP4, pasp 4:3), no sound.
        ("sar.mp4", vec!["-f", "lavfi", "-i", "testsrc2=size=240x180:rate=25:duration=2", "-vf", "setsar=4/3", "-c:v", "libx264", "-pix_fmt", "yuv420p"]),
        // A still image.
        ("still.png", vec!["-f", "lavfi", "-i", "testsrc2=size=64x48", "-frames:v", "1"]),
        // Colour-tagged H.264 (VUI and colr: BT.709 primaries / transfer / matrix, limited range).
        ("bt709.mp4", vec!["-f", "lavfi", "-i", "testsrc2=size=240x180:rate=25:duration=2", "-c:v", "libx264", "-pix_fmt", "yuv420p", "-color_primaries", "bt709", "-color_trc", "bt709", "-colorspace", "bt709", "-color_range", "tv"]),
        // Colour-tagged VP9 in WebM (Colour element and VP9 colour space: SMPTE 170M).
        ("tags.webm", vec!["-f", "lavfi", "-i", "testsrc2=size=240x180:rate=25:duration=2", "-c:v", "libvpx-vp9", "-pix_fmt", "yuv420p", "-b:v", "0", "-crf", "30", "-color_primaries", "smpte170m", "-color_trc", "smpte170m", "-colorspace", "smpte170m", "-color_range", "tv"]),
        // HEVC whose only aspect ratio is its VUI's (4:3; setsar=0 keeps pasp out).
        ("vui.mp4", vec!["-f", "lavfi", "-i", "testsrc2=size=240x180:rate=25:duration=2", "-vf", "setsar=0", "-c:v", "libx265", "-pix_fmt", "yuv420p", "-x265-params", "sar=4\\:3:log-level=error"]),
    ];
    let mut v: Vec<(&'static str, String)> = make
        .into_iter()
        .map(|(name, args)| {
            let p = ff.path(name);
            let mut a = args.clone();
            if args.contains(&"libx264") {
                a.extend(crate::decode::for_openh264());
            }
            a.push(&p);
            ff.run(&a);
            (name, p)
        })
        .collect();
    // A phone-style upright video: the H.264 MP4 with a 90 degree display matrix.
    let rot = ff.path("rot.mp4");
    ff.run(&["-display_rotation", "90", "-i", &v[0].1, "-c", "copy", &rot]);
    v.push(("rot.mp4", rot));
    v
}

fn ours(input: &str, output: &str, o: &Options) -> Result<()> {
    convert(Path::new(input), Path::new(output), o, &mut |_| {}, &AtomicBool::new(false))
}

struct Case {
    input: &'static str,
    o: Options,
    /// The source's stream language is known to be dropped (a known gap: the converter
    /// copies no metadata; FFmpeg writes the language into Opus tags): compare without it.
    no_language: bool,
}

fn case(input: &'static str, preset: Preset, f: impl FnOnce(&mut Options)) -> Case {
    let mut o = Options::new(preset);
    f(&mut o);
    Case { input, o, no_language: false }
}

/// Video and sound compared per output; prints one line per case for the notes.
fn compare(ff: &RefFfmpeg, c: &Case, input: &str, idx: usize) {
    let ext = match c.o.preset {
        Preset::Mp4H264 | Preset::Mp4H265 => "mp4",
        Preset::WebmVp9 | Preset::WebmAv1 => "webm",
        Preset::Gif => "gif",
        Preset::Webp => "webp",
        Preset::Apng => "apng",
        Preset::Mp3 => "mp3",
        Preset::Opus => "opus",
        Preset::Wav => "wav",
    };
    let (want, got) = (ff.path(&format!("ff{idx}.{ext}")), ff.path(&format!("ours{idx}.{ext}")));
    let t0 = std::time::Instant::now();
    ours(input, &got, &c.o).unwrap_or_else(|e| panic!("case {idx} {:?}: {e:#}", c.o));
    let ms = t0.elapsed().as_millis();
    let mut args = captare_args(input, &want, &c.o);
    if c.o.preset == Preset::Mp4H264 && c.input != "tone.wav" {
        // As our side under test was set up (see x264_banner::asm).
        let d = crate::demux::any::Demuxer::open(Path::new(&got)).unwrap().unwrap();
        let w = d.tracks().iter().find_map(|t| if let crate::TrackKind::Video { width, .. } = t.kind { Some(width) } else { None }).expect("a video track");
        if let Some(asm) = crate::x264_banner::asm(w) {
            let out = args.pop().unwrap();
            args.extend(["-x264-params".into(), format!("asm={asm}"), out]);
        }
    }
    let mut libaom = false;
    if c.o.preset == Preset::WebmAv1 && !ff.run_log(&["-v", "error", "-h", "encoder=libsvtav1"]).contains("libsvtav1") {
        // An FFmpeg without SVT-AV1 (like the essentials build): Captare then ran libaom
        // (video.rs `with_libaom`), so the reference is that.
        libaom = true;
        let mut a = args.clone();
        let i = a.iter().position(|x| x == "libsvtav1").unwrap();
        a[i] = "libaom-av1".into();
        let p = a.iter().position(|x| x == "-preset").unwrap();
        a.splice(p..p + 2, ["-cpu-used", "6", "-row-mt", "1", "-b:v", "0"].map(String::from));
        run_ff(ff, &a);
    } else {
        run_ff(ff, &args);
    }
    let label = format!("#{idx} {} {} q{} fps {:?} width {:?} start {:?} end {:?}", c.input, c.o.preset.name(), c.o.quality, c.o.fps, c.o.width, c.o.start, c.o.end);
    let mut notes = Vec::new();
    let (dw, dg) = (duration_line(ff, &want), duration_line(ff, &got));
    notes.push(format!("ffmpeg [{dw}] ours [{dg}]"));
    let (wb, gb) = (std::fs::read(&want).unwrap(), std::fs::read(&got).unwrap());
    if wb == gb {
        notes.push("file byte-identical".into());
    }
    let has_video = c.o.preset.video() && c.input != "tone.wav";
    if has_video {
        match c.o.preset {
            Preset::Mp4H264 | Preset::WebmVp9 => {
                let h264 = c.o.preset == Preset::Mp4H264;
                // x264's version text is the reference build's own (see x264_banner): for
                // H.264 the packets' sizes and checksums are left to the byte comparison below,
                // which takes out that revision alone.
                let lines = |v: Vec<String>| if h264 { v.iter().map(|l| l.split(',').enumerate().filter(|(i, _)| !matches!(i, 3 | 4)).map(|(_, f)| f).collect::<Vec<_>>().join(",")).collect() } else { v };
                let (pw, pg) = (lines(packets(ff, &want, "0:v")), lines(packets(ff, &got, "0:v")));
                let same = pw.iter().zip(&pg).filter(|(a, b)| a == b).count();
                notes.push(format!("video packets {}/{} identical (ffmpeg {})", same, pg.len(), pw.len()));
                if pw != pg {
                    for (i, (a, b)) in pw.iter().zip(&pg).enumerate().filter(|(_, (a, b))| a != b).take(3) {
                        eprintln!("  packet {i}: ffmpeg {a} / ours {b}");
                    }
                }
                assert_eq!(pw, pg, "{label}: video packets differ");
                if h264 {
                    let (dw, dg) = (video_packets(&want), video_packets(&got));
                    assert_eq!(dw.len(), dg.len(), "{label}: video packet count");
                    for (i, (a, b)) in dw.iter().zip(&dg).enumerate() {
                        assert!(crate::x264_banner::avcc(a) == crate::x264_banner::avcc(b), "{label}: video packet {i} differs ({} vs {} bytes)", b.len(), a.len());
                    }
                }
                let fmt = if h264 { "h264" } else { "ivf" };
                let (ew, eg) = (elementary(ff, &want, fmt), elementary(ff, &got, fmt));
                let (ew, eg) = if h264 { (crate::x264_banner::annex_b(&ew), crate::x264_banner::annex_b(&eg)) } else { (ew, eg) };
                assert!(ew == eg, "{label}: the {fmt} elementary streams differ");
                notes.push(format!("{fmt} elementary stream identical"));
            }
            Preset::Mp4H265 => {
                let (pw, pg) = (picture_md5(ff, &want, "yuv420p"), picture_md5(ff, &got, "yuv420p"));
                let same = pw.iter().zip(&pg).filter(|(a, b)| a == b).count();
                notes.push(format!("decoded pictures {}/{} identical (ffmpeg {})", same, pg.len(), pw.len()));
                let ts = |v: &[String]| v.iter().map(|l| l.splitn(3, ',').take(2).collect::<Vec<_>>().join(",")).collect::<Vec<_>>();
                assert_eq!(ts(&packets(ff, &want, "0:v")), ts(&packets(ff, &got, "0:v")), "{label}: packet timing differs");
                assert_eq!(pw, pg, "{label}: decoded pictures differ");
            }
            Preset::Gif => {
                assert!(wb == gb, "{label}: GIF differs ({} vs {} bytes)", gb.len(), wb.len());
            }
            Preset::Apng => {
                let (pw, pg) = (picture_md5(ff, &want, "rgb24"), picture_md5(ff, &got, "rgb24"));
                let same = pw.iter().zip(&pg).filter(|(a, b)| a == b).count();
                notes.push(format!("decoded pictures {}/{} identical (ffmpeg {})", same, pg.len(), pw.len()));
                assert_eq!(pw, pg, "{label}: decoded APNG pictures differ");
            }
            _ => {
                // WebM AV1, WebP: other library versions / input layout: compare pictures,
                // and with libaom as the reference or for WebP (libwebp fed BGRA here,
                // yuv420p by FFmpeg) each against the input's own pictures.
                let (pw, pg) = (pictures(ff, &want), pictures(ff, &got));
                let p = psnr(&pw, &pg);
                notes.push(format!("decoded {} vs {} bytes, PSNR {p:.2} dB", pg.len(), pw.len()));
                assert_eq!(pw.len(), pg.len(), "{label}: picture count");
                if libaom || c.o.preset == Preset::Webp {
                    let src = ff.path(&format!("src{idx}.nut"));
                    let mut a = captare_args(input, &src, &c.o);
                    let i = a.iter().position(|x| x == "-c:v").unwrap();
                    a.truncate(i);
                    a.extend(["-c:v", "rawvideo", "-an", "-f", "nut", &src].map(String::from));
                    run_ff(ff, &a);
                    let sp = pictures(ff, &src);
                    let (ours, theirs) = (psnr(&sp, &pg), psnr(&sp, &pw));
                    notes.push(format!("PSNR vs source: ours {ours:.2} dB, ffmpeg's{} {theirs:.2} dB", if libaom { " (libaom: no SVT-AV1 in it)" } else { "" }));
                    // WebP: the same yuv420p pictures reach libwebp (the H.264 cases prove
                    // the scaled YUV identical); the reference's libwebp build differs from
                    // ours, so its VP8 partitions differ by a few bits.
                    let slack = if c.o.preset == Preset::Webp { 0.1 } else { 1.0 };
                    assert!(ours >= theirs - slack, "{label}: ours {ours:.2} dB vs source, ffmpeg's {theirs:.2} dB");
                } else {
                    assert!(p >= 40.0, "{label}: PSNR {p:.2}");
                }
                if c.o.preset == Preset::Webp {
                    // Frame times (the ANMF durations).
                    let ts = |f: &str| picture_md5(ff, f, "rgb24").iter().map(|l| l.splitn(4, ',').take(3).collect::<Vec<_>>().join(",")).collect::<Vec<_>>();
                    assert_eq!(ts(&want), ts(&got), "{label}: frame times differ");
                }
                if c.o.preset == Preset::WebmAv1 {
                    let ts = |v: Vec<String>| v.iter().map(|l| l.splitn(3, ',').take(2).collect::<Vec<_>>().join(",")).collect::<Vec<_>>();
                    assert_eq!(ts(packets(ff, &want, "0:v")), ts(packets(ff, &got, "0:v")), "{label}: packet timing differs");
                }
            }
        }
    }
    let has_audio = c.o.preset.audio() && !c.input.starts_with("silent") && !matches!(c.input, "anim.gif" | "sar.mp4" | "bt709.mp4" | "tags.webm" | "vui.mp4");
    if has_audio {
        let (sw, sg) = (sound(ff, &want), sound(ff, &got));
        let s = snr(&sw, &sg);
        let identical_pkts = if ext == "wav" { None } else { Some(packets(ff, &want, "0:a") == packets(ff, &got, "0:a")) };
        notes.push(format!("sound {} vs {} samples, SNR vs ffmpeg {s:.1} dB{}", sg.len(), sw.len(), match identical_pkts {
            Some(true) => ", packets identical",
            Some(false) => ", packets differ",
            None => "",
        }));
        // (A cut Matroska file's holes are within 1 ms, see below.)
        let rounded = c.input.starts_with("hole") && !c.input.ends_with(".mp4") && c.o.start.is_some();
        assert!(sw.len().abs_diff(sg.len()) <= if rounded { 48 * 2 } else { 0 }, "{label}: sound length {} and {}", sw.len(), sg.len());
        if s < 30.0 && c.o.start.is_none() && c.o.end.is_none() && c.o.preset.audio() {
            // two lossy encodes of a hard signal (3.0 AAC at 160 kb/s): each against the
            // source instead; ours as close to it as ffmpeg's
            // the source at the output's rate
            let rate = stream_lines(&want).iter().find_map(|l| l.split(", ").find_map(|p| p.strip_suffix(" Hz").map(str::to_string))).expect("output rate");
            let src: Vec<f32> = ff.run(&["-v", "error", "-i", input, "-map", "0:a", "-ar", &rate, "-f", "f32le", "-"]).as_chunks::<4>().0.iter().map(|c| f32::from_le_bytes(*c)).collect();
            let n = src.len().min(sw.len());
            let (ours, theirs) = (snr(&src[..n], &sg[..n]), snr(&src[..n], &sw[..n]));
            notes.push(format!("SNR vs source: ours {ours:.1} dB, ffmpeg's {theirs:.1} dB"));
            assert!(ours >= theirs - 0.5, "{label}: SNR vs source ours {ours:.1}, ffmpeg's {theirs:.1}");
        } else if rounded && s < 30.0 {
            // Matroska's times are whole milliseconds: FFmpeg cuts the sound at those, ours at
            // the exact sample. The same sound, then, up to 1 ms (48 samples) apart: in one
            // block before the hole and one after it.
            let ch = 2;
            let near = |w: &[f32], g: &[f32]| (0..=48 * ch).step_by(ch).flat_map(|d| [snr(&w[d..], g), snr(w, &g[d..])]).fold(f64::MIN, f64::max);
            let (before, after) = (48000 * 2 / 5 * ch, 48000 * 7 / 10 * ch);
            let (a, b) = (near(&sw[..before], &sg[..before]), near(&sw[after..], &sg[after..]));
            notes.push(format!("lined up: SNR {a:.1} dB before the hole, {b:.1} dB after"));
            assert!(a.min(b) >= 25.0, "{label}: lined up SNR {a:.1} and {b:.1}");
        } else {
            assert!(s >= 30.0, "{label}: SNR {s:.1}");
        }
        if has_video {
            // A/V sync: the sound's first packet time equals ffmpeg's.
            let first = |f: &str| packets(ff, f, "0:a").first().map(|l| l.splitn(3, ',').take(2).collect::<Vec<_>>().join(",")).unwrap_or_default();
            assert_eq!(first(&want), first(&got), "{label}: first sound packet");
        }
        if ext != "wav" {
            // Matroska's times are whole milliseconds: after a hole FFmpeg's and ours are the
            // same to one.
            let slack = if c.input.ends_with(".mkv") || c.input.ends_with(".webm") { if ext == "mp4" { 48 } else { 1 } } else { 0 };
            let times = |f: &str| packets(ff, f, "0:a").iter().map(|l| l.split(',').nth(1).unwrap().trim().parse::<i64>().unwrap()).collect::<Vec<_>>();
            let (w, g) = (times(&want), times(&got));
            let other = w.iter().zip(&g).position(|(a, b)| (a - b).abs() > slack);
            assert!(w.len() == g.len() && other.is_none(), "{label}: times of the sound: {} and {} packets, {:?}", w.len(), g.len(), other.map(|i| (i, w[i], g[i])));
        }
    }
    assert_eq!(dw, dg, "{label}: duration / start");
    let (mut lw, lg) = (stream_lines(&want), stream_lines(&got));
    if c.no_language {
        lw = lw.into_iter().map(|l| l.replacen("(und)", "", 1)).collect();
    }
    assert_eq!(lw, lg, "{label}: stream descriptions differ");
    eprintln!("RESULT {label} | {} | {ms} ms", notes.join("; "));
}

#[test]
fn matches_ffmpeg() {
    let Some(ff) = ffmpeg() else { return };
    let ins = inputs(&ff);
    let path = |n: &str| ins.iter().find(|(name, _)| *name == n).map(|(_, p)| p.clone()).unwrap();
    let only = std::env::var("CAPTARE_CONVERT_CASE").ok();
    let cases = [
        case("h264.mp4", Preset::Mp4H264, |_| {}),
        case("h264.mp4", Preset::Mp4H264, |o| {
            o.start = Some(1.1);
            o.end = Some(3.3);
            o.fps = Some(15);
            o.width = Some(201);
        }),
        case("vp9.webm", Preset::Mp4H264, |o| o.quality = 28),
        case("anim.gif", Preset::Mp4H264, |_| {}),
        case("tone.wav", Preset::Mp4H264, |o| o.end = Some(2.0)),
        case("h264.mp4", Preset::Mp4H265, |o| o.start = Some(0.52)),
        case("h264.mp4", Preset::WebmVp9, |o| {
            o.start = Some(0.5);
            o.width = Some(160);
        }),
        case("vp9.webm", Preset::WebmVp9, |o| o.fps = Some(12)),
        case("vp9.webm", Preset::WebmAv1, |_| {}),
        case("h264.mp4", Preset::Gif, |o| {
            o.fps = Some(10);
            o.width = Some(161);
        }),
        case("anim.gif", Preset::Gif, |_| {}),
        case("vp9.webm", Preset::Gif, |o| {
            o.start = Some(0.7);
            o.end = Some(2.1);
        }),
        case("h264.mp4", Preset::Webp, |o| {
            o.fps = Some(10);
            o.width = Some(160);
        }),
        case("h264.mp4", Preset::Apng, |o| {
            o.fps = Some(5);
            o.width = Some(96);
        }),
        case("tone.wav", Preset::Mp3, |_| {}),
        case("h264.mp4", Preset::Mp3, |o| {
            o.start = Some(1.0);
            o.end = Some(2.5);
        }),
        case("tone.wav", Preset::Opus, |_| {}),
        case("vp9.webm", Preset::Opus, |o| o.start = Some(0.25)),
        case("tone.wav", Preset::Wav, |o| o.start = Some(0.333)),
        case("h264.mp4", Preset::Wav, |o| {
            o.start = Some(1.0);
            o.end = Some(2.5);
        }),
        case("rot.mp4", Preset::Mp4H264, |o| o.width = Some(120)),
        case("rot.mp4", Preset::Gif, |o| o.fps = Some(5)),
        case("sar.mp4", Preset::Mp4H264, |_| {}),
        case("sar.mp4", Preset::WebmVp9, |o| o.width = Some(161)),
        case("sar.mp4", Preset::Gif, |o| o.fps = Some(5)),
        case("sar.mp4", Preset::Apng, |o| o.fps = Some(5)),
        case("sar.mp4", Preset::Mp4H265, |o| o.width = Some(200)),
        case("bt709.mp4", Preset::Mp4H264, |_| {}),
        case("bt709.mp4", Preset::WebmVp9, |_| {}),
        case("bt709.mp4", Preset::Mp4H265, |_| {}),
        case("tags.webm", Preset::Mp4H264, |_| {}),
        case("vui.mp4", Preset::Gif, |o| o.fps = Some(5)),
        case("vui.mp4", Preset::Mp4H264, |o| o.width = Some(160)),
        case("tone22.wav", Preset::Opus, |_| {}),
        case("tone22.wav", Preset::Opus, |o| o.start = Some(0.4)),
        // 16 macroblocks wide: x264 with all the processor has, AVX-512 too.
        case("h264.mp4", Preset::Mp4H264, |o| o.width = Some(256)),
    ];
    for (i, c) in cases.iter().enumerate() {
        if only.as_deref().is_some_and(|o| o.split(',').all(|n| n.parse::<usize>().ok() != Some(i))) {
            continue;
        }
        compare(&ff, c, &path(c.input), i);
        if c.o.preset == Preset::Mp4H264 && c.o.width == Some(256) {
            crate::x264_banner::note_avx512("conversion 256 pixels wide");
        }
    }
}

/// HE-AAC (SBR, parametric stereo, signalled in the config or only in the stream), 960-sample
/// frames and multichannel AAC (3.0, 5.1, FL+FR+FC+LFE+FLC+FRC) as sources: FFmpeg's
/// conformance samples (CAPTARE_FATE_AAC), into the sound presets and MP4.
#[test]
fn aac_sources_convert_like_ffmpeg() {
    let Some(ff) = ffmpeg() else { return };
    let Some(dir) = std::env::var_os("CAPTARE_FATE_AAC") else {
        eprintln!("CAPTARE_FATE_AAC not set: skipped");
        return;
    };
    let mut ins: Vec<(&'static str, String)> = Vec::new();
    for (name, file) in [("he_ps.mp4", "al_sbr_ps_04_new"), ("he_51.mp4", "al_sbr_cm_48_5.1"), ("lc960.mp4", "al04sf_48"), ("lc30.mp4", "al06_44"), ("lc51_96k.mp4", "al07_96")] {
        let p = Path::new(&dir).join(format!("{file}.mp4"));
        if p.exists() {
            ins.push((name, p.to_string_lossy().into_owned()));
        }
    }
    // HE-AAC v2 whose config says plain AAC: through ADTS and back
    if let Some((_, he)) = ins.iter().find(|(n, _)| *n == "he_ps.mp4").cloned() {
        let adts = ff.path("he.aac");
        ff.run(&["-v", "error", "-i", &he, "-c:a", "copy", "-f", "adts", &adts]);
        let implicit = ff.path("he_implicit.mp4");
        ff.run(&["-v", "error", "-i", &adts, "-c:a", "copy", &implicit]);
        ins.push(("he_implicit.mp4", implicit));
    }
    let mut i = 100;
    for (name, path) in &ins {
        // FL+FR+FC+LFE+FLC+FRC: not a layout Opus takes; ffmpeg fails, and so does Captare
        let opus_refused = *name == "he_51.mp4";
        if opus_refused {
            let err = ours(path, &ff.path("refused.opus"), &Options::new(Preset::Opus)).unwrap_err().to_string();
            eprintln!("RESULT {name} opus refused: {err}");
            assert!(err.contains("FL+FR+FC+LFE+FLC+FRC"), "{err}");
            let exe = std::env::var_os("CAPTARE_REF_FFMPEG").unwrap_or("ffmpeg".into());
            for (codec, says) in [("libopus", "Invalid channel layout"), ("aac", "Unsupported channel layout")] {
                let out = std::process::Command::new(&exe).args(["-hide_banner", "-nostdin", "-v", "error", "-i", path, "-c:a", codec, "-f", "null", "-"]).stdin(std::process::Stdio::null()).output().expect("ffmpeg");
                let log = String::from_utf8_lossy(&out.stderr);
                assert!(!out.status.success() && log.contains(says), "ffmpeg's {codec} took it: {log}");
            }
        }
        for preset in [Preset::Wav, Preset::Mp3, Preset::Opus] {
            if opus_refused && preset == Preset::Opus {
                continue;
            }
            let mut c = case(name, preset, |_| {});
            c.no_language = preset == Preset::Opus;
            compare(&ff, &c, path, i);
            i += 1;
        }
        // A cut: FFmpeg's `-ss` before `-i` starts its decoder cold at the cut (SBR and PS
        // then take two frames to settle), where Captare decodes from earlier packets; so
        // the reference is the whole stream decoded, then cut (`-ss` after `-i`).
        let cut = ff.path(&format!("cut{i}.wav"));
        ours(path, &cut, &case(name, Preset::Wav, |o| {
            o.start = Some(1.3);
            o.end = Some(3.1);
        }).o)
        .unwrap();
        // 16-bit both (the WAV clips what decodes past full scale, as ffmpeg's does)
        let s16 = |b: Vec<u8>| -> Vec<i16> { b.as_chunks::<2>().0.iter().map(|c| i16::from_le_bytes(*c)).collect() };
        let want = s16(ff.run(&["-v", "error", "-i", path, "-ss", "1.300", "-t", "1.800", "-f", "s16le", "pipe:1"]));
        let got = s16(ff.run(&["-v", "error", "-i", &cut, "-f", "s16le", "pipe:1"]));
        let worst = got.iter().zip(&want).map(|(a, b)| (*a as i32 - *b as i32).abs()).max().unwrap_or(0);
        eprintln!("RESULT #{i} {name} wav cut 1.3-3.1 | {} vs {} samples, worst {worst} against the whole decode cut", got.len(), want.len());
        assert_eq!(got.len(), want.len(), "#{i} {name}: cut length");
        assert!(worst <= 1, "#{i} {name}: cut off by {worst}");
        i += 1;
        // with pictures (the AAC copied as it is) into MP4 and WebM
        let video = ff.path(&format!("v_{name}"));
        ff.run(&[&["-v", "error", "-f", "lavfi", "-i", "testsrc2=size=160x120:rate=25:duration=4", "-i", path, "-map", "0:v", "-map", "1:a", "-c:v", "libx264", "-pix_fmt", "yuv420p", "-c:a", "copy", "-shortest"][..], crate::decode::for_openh264(), &[&video]].concat());
        let vname: &'static str = Box::leak(format!("v_{name}").into_boxed_str());
        for preset in [Preset::Mp4H264, Preset::WebmVp9] {
            if opus_refused {
                // nor does AAC take it (aacenc.c: "Unsupported channel layout")
                let err = ours(&video, &ff.path(&format!("refused{i}.{}", if preset == Preset::Mp4H264 { "mp4" } else { "webm" })), &Options::new(preset)).unwrap_err().to_string();
                eprintln!("RESULT {vname} {} refused: {err}", preset.name());
                assert!(err.contains("FL+FR+FC+LFE+FLC+FRC"), "{err}");
                continue;
            }
            compare(&ff, &case(vname, preset, |o| o.width = Some(96)), &video, i);
            i += 1;
        }
    }
}

#[test]
fn bad_inputs_and_cancel() {
    let Some(ff) = ffmpeg() else { return };
    let ins = inputs(&ff);
    let path = |n: &str| ins.iter().find(|(name, _)| *name == n).map(|(_, p)| p.clone()).unwrap();
    let out = ff.path("out.mp4");
    // A still image is not a video.
    let e = ours(&path("still.png"), &out, &Options::new(Preset::Mp4H264)).unwrap_err();
    assert!(format!("{e:#}").contains("still image"), "{e:#}");
    assert!(!Path::new(&out).exists());
    // Garbage.
    let junk = ff.file("junk.mp4", &(0..50_000u32).map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8).collect::<Vec<_>>());
    assert!(ours(&junk, &out, &Options::new(Preset::Mp4H264)).is_err());
    assert!(!Path::new(&out).exists());
    // Sound only into GIF: no pictures.
    assert!(ours(&path("tone.wav"), &ff.path("x.gif"), &Options::new(Preset::Gif)).is_err());
    assert!(!Path::new(&ff.path("x.gif")).exists());
    // A truncated MP4: an error or a shorter file, never a panic; no output left on error.
    let whole = std::fs::read(path("h264.mp4")).unwrap();
    let cut = ff.file("cut.mp4", &whole[..whole.len() / 2]);
    let r = ours(&cut, &out, &Options::new(Preset::Mp4H264));
    eprintln!("truncated MP4: {:?}", r.as_ref().map_err(|e| format!("{e:#}")));
    assert_eq!(r.is_ok(), Path::new(&out).exists());
    let _ = std::fs::remove_file(&out);
    // Same file in and out.
    assert!(ours(&path("h264.mp4"), &path("h264.mp4"), &Options::new(Preset::Mp4H264)).is_err());
    assert!(Path::new(&path("h264.mp4")).exists());
    // Cancel after the first progress report: an error, the output removed.
    for preset in [Preset::Mp4H264, Preset::Gif, Preset::Mp3, Preset::Webp] {
        let out = ff.path(&format!("cancel.{}", preset.name()));
        let cancel = AtomicBool::new(false);
        let mut calls = 0;
        let r = convert(Path::new(&path("h264.mp4")), Path::new(&out), &Options::new(preset), &mut |_| {
            calls += 1;
            cancel.store(true, Ordering::Relaxed);
        }, &cancel);
        let e = r.unwrap_err();
        assert!(format!("{e:#}").contains("cancelled"), "{preset:?}: {e:#}");
        assert!(calls >= 1);
        assert!(!Path::new(&out).exists(), "{preset:?}: output left after cancel");
    }
    // Progress goes up to about the duration.
    let mut last = 0.0;
    ours_progress(&path("h264.mp4"), &ff.path("p.mp3"), &mut |s| {
        assert!(s + 1e-9 >= last, "progress went back from {last} to {s}");
        last = s;
    });
    assert!((last - 4.0).abs() < 0.1, "progress ended at {last}");
}

fn ours_progress(input: &str, output: &str, p: &mut dyn FnMut(f64)) {
    convert(Path::new(input), Path::new(output), &Options::new(Preset::Mp3), p, &AtomicBool::new(false)).unwrap();
}

#[test]
fn vfr_sync_like_ffmpeg() {
    // 25 fps into 1/25: every picture keeps its slot.
    let mut s = VfrSync { tb_out: Rational::new(1, 25), next_pts: 0 };
    let tb = Rational::new(1, 12800);
    for i in 0..10 {
        assert_eq!(s.push(i * 512, 512, tb), Some((i, 1)));
    }
    // Two pictures in the same slot: the second is dropped (delta <= -0.6).
    let mut s = VfrSync { tb_out: Rational::new(1, 10), next_pts: 0 };
    let tb = Rational::new(1, 1000);
    assert_eq!(s.push(0, 10, tb), Some((0, 0)));
    assert_eq!(s.push(10, 10, tb), None);
    // A gap: the next picture jumps to its own time.
    assert_eq!(s.push(500, 100, tb), Some((5, 1)));
    assert_eq!(snap_rate(Rational::new(2997, 100)), Rational::new(30000, 1001));
    assert_eq!(snap_rate(Rational::new(15360, 512)), Rational::new(30, 1));
    assert_eq!(snap_rate(Rational::new(1000, 41)), Rational::new(1000, 41));
    assert_eq!(nearest_rate(44100, &[48000, 24000, 16000, 12000, 8000]), 48000);
    assert_eq!(nearest_rate(32000, &[48000, 24000, 16000, 12000, 8000]), 24000);
    assert_eq!(micros(1.2345), 1_234_000);
}

/// VP9 input where the system has no decoder for it (Windows without the Store's extension):
/// what FFmpeg makes of it, all the same.
#[test]
fn vp9_converts_without_the_systems_decoder() {
    let Some(ff) = ffmpeg() else { return };
    let inputs = inputs(&ff);
    let cases = [
        case("vp9.webm", Preset::Mp4H264, |_| {}),
        case("vp9.webm", Preset::WebmVp9, |o| (o.start, o.end, o.width) = (Some(0.7), Some(2.1), Some(200))),
        case("tags.webm", Preset::Mp4H264, |_| {}),
        case("vp9.webm", Preset::Gif, |o| o.fps = Some(10)),
    ];
    for (i, c) in cases.iter().enumerate() {
        let input = &inputs.iter().find(|(n, _)| *n == c.input).unwrap().1;
        crate::decode::lacking::without("vp9", || compare(&ff, c, input, 900 + i));
    }
}

/// What Captare's own decoders give is converted as FFmpeg converts it: every codec, 8 to 12
/// bits, each chroma layout, gray and RGB, limited and full range, turned, trimmed and resized.
#[test]
fn own_decoders_convert_as_ffmpeg() {
    let Some(ff) = ffmpeg() else { return };
    let x265 = &["-c:v", "libx265", "-x265-params", "log-level=error:keyint=20"][..];
    let aom = &["-c:v", "libaom-av1", "-cpu-used", "8", "-crf", "35", "-g", "20"][..];
    let vp9 = &["-c:v", "libvpx-vp9", "-deadline", "realtime", "-cpu-used", "8", "-b:v", "0", "-crf", "35", "-g", "20"][..];
    let trim = |o: &mut Options| (o.start, o.end) = (Some(0.5), Some(1.4));
    let small = |o: &mut Options| (o.start, o.end, o.width, o.fps) = (Some(0.5), Some(1.4), Some(150), Some(10));
    type Change<'a> = &'a dyn Fn(&mut Options);
    let files: [(&'static str, &str, &[&str], &[&str]); 21] = [
        ("8.webm", "yuv420p", &["-c:v", "libvpx", "-b:v", "500k", "-g", "20"], &[]),
        ("9-444.webm", "yuv444p", vp9, &[]),
        ("9-440.mkv", "yuv440p", vp9, &[]),
        ("9-rgb.mkv", "gbrp", vp9, &[]),
        ("a.mp4", "yuv420p", aom, &[]),
        ("a-10.mkv", "yuv420p10le", aom, &[]),
        ("a-10full.mp4", "yuv420p10le", aom, &["-color_range", "pc", "-colorspace", "bt709", "-color_primaries", "bt709", "-color_trc", "bt709"]),
        ("a-gray.mkv", "gray", aom, &[]),
        ("a-gray709.mkv", "gray", aom, &["-vf", "setparams=range=tv:color_primaries=bt709:color_trc=bt709:colorspace=bt709"]),
        ("h-rgb709.mkv", "gbrp", x265, &["-vf", "format=gbrp,setparams=range=pc:color_primaries=bt709:color_trc=iec61966-2-1:colorspace=gbr"]),
        ("a-full.webm", "yuv420p", aom, &["-color_range", "pc"]),
        ("h.mp4", "yuv420p", x265, &[]),
        ("h-full.mkv", "yuv420p", x265, &["-color_range", "pc"]),
        ("h-10.mp4", "yuv420p10le", x265, &[]),
        ("h-10full.mkv", "yuv420p10le", x265, &["-color_range", "pc"]),
        ("h-10bt2020.mkv", "yuv420p10le", x265, &["-color_range", "tv", "-colorspace", "bt2020nc", "-color_primaries", "bt2020", "-color_trc", "arib-std-b67"]),
        ("h-12.mkv", "yuv420p12le", x265, &[]),
        ("h-422-10.mkv", "yuv422p10le", x265, &[]),
        ("h-444.mkv", "yuv444p", x265, &[]),
        ("h-444-10.mkv", "yuv444p10le", x265, &[]),
        ("h-gray10.mkv", "gray10le", x265, &[]),
    ];
    let mut made: Vec<(&'static str, String)> = files
        .iter()
        .map(|(name, pix, args, more)| {
            let p = ff.path(name);
            ff.run(&[&["-v", "error", "-f", "lavfi", "-i", "testsrc2=size=321x180:rate=25:duration=2,noise=alls=5:allf=t", "-f", "lavfi", "-i", "sine=duration=2:sample_rate=48000", "-pix_fmt", pix][..], args, more, &["-c:a", "libopus", &p]].concat());
            (*name, p)
        })
        .collect();
    for (name, from) in [("h-turned.mp4", "h-10.mp4"), ("a-turned.mp4", "a.mp4")] {
        let p = ff.path(name);
        ff.run(&["-v", "error", "-display_rotation", "90", "-i", &ff.path(from), "-c", "copy", &p]);
        made.push((name, p));
    }
    let mut n = 1000;
    let only = std::env::var("CAPTARE_TEST_ONLY").unwrap_or_default();
    for (name, p) in made.iter().filter(|m| only.is_empty() || only.split(',').any(|o| o == m.0)) {
        let changes: [(Preset, Change); 4] = [(Preset::Mp4H264, &|_| {}), (Preset::Mp4H264, &small), (Preset::WebmVp9, &trim), (Preset::Gif, &small)];
        for (preset, change) in changes {
            crate::decode::lacking::without("vp8,vp9,av1,hevc", || compare(&ff, &case(name, preset, change), p, n));
            n += 1;
        }
    }
}

/// Pictures by our decoders beside sound only the system's decoders read, which takes reading
/// the file by its own demuxers.
#[test]
fn own_pictures_beside_the_systems_sound() {
    let Some(ff) = ffmpeg() else { return };
    let x265 = &["-c:v", "libx265", "-x265-params", "log-level=error:keyint=20"][..];
    let files: [(&'static str, &[&str], &[&str]); 7] = [
        ("vp8-vorbis.webm", &["-c:v", "libvpx", "-b:v", "500k", "-g", "20"], &["-c:a", "libvorbis"]),
        ("vp9-vorbis.webm", &["-c:v", "libvpx-vp9", "-deadline", "realtime", "-cpu-used", "8", "-g", "20"], &["-c:a", "libvorbis"]),
        ("av1-flac.mkv", &["-c:v", "libaom-av1", "-cpu-used", "8", "-crf", "35", "-g", "20"], &["-c:a", "flac"]),
        ("hevc-vorbis.mkv", x265, &["-c:a", "libvorbis"]),
        ("hevc10-flac.mkv", x265, &["-c:a", "flac", "-pix_fmt", "yuv420p10le"]),
        ("hevc-mp3.ts", x265, &["-c:a", "libmp3lame"]),
        ("hevc-mp2.ts", x265, &["-c:a", "mp2"]),
    ];
    for (name, video, sound) in files {
        let f = ff.path(name);
        ff.run(&[&["-v", "error", "-f", "lavfi", "-i", "testsrc2=size=161x96:rate=25:duration=2", "-f", "lavfi", "-i", "sine=duration=2:sample_rate=48000", "-pix_fmt", "yuv420p"][..], video, sound, &[&f]].concat());
        // The pictures alone are compared with FFmpeg's elsewhere: here the sound may not change
        // them.
        let read = |sound: bool| {
            let mut r = crate::decode::Reader::open(std::path::Path::new(&f), true, sound).unwrap();
            assert_eq!(r.audio.is_some(), sound, "{name}");
            let mut all = Vec::new();
            for from in [None, Some(1.1)] {
                if let Some(secs) = from {
                    r.seek(secs).unwrap();
                }
                while let Some(p) = r.next_picture().unwrap() {
                    let crate::decode::Pixels::Planes(f) = p.pixels else { panic!("{name}: not by our decoder") };
                    all.push((p.time, f.planes));
                }
                if sound {
                    let (_, time) = r.next_sound().unwrap().expect(name);
                    // (A seek may land before the place asked for: what is too early is dropped.)
                    let from = from.unwrap_or(0.0);
                    assert!(time < from + 0.1, "{name}: sound at {time}, asked for {from}");
                }
            }
            all
        };
        crate::decode::lacking::without("vp8,vp9,av1,hevc", || {
            let (with, alone) = (read(true), read(false));
            assert!(with.len() > 70, "{name}: {} pictures", with.len());
            assert!(with == alone, "{name}: the pictures differ");
        });
    }
}

/// AC-3 and E-AC-3 in every container FFmpeg writes them into, stereo and 5.1, with levels of
/// their own for the mix into two channels, whole and trimmed.
#[test]
fn ac3_sources_convert_as_ffmpeg() {
    let Some(ff) = ffmpeg() else { return };
    let levels = &["-center_mixlev", "0.5", "-surround_mixlev", "0.5"][..];
    let files: [(&'static str, &str, &[&str], &[&str]); 8] = [
        ("ac3.mkv", "ac3", &["-ac", "2"], &["-c:v", "libx264"]),
        ("ac3-51.mkv", "ac3", levels, &["-c:v", "libx264"]),
        ("ac3-51.mp4", "ac3", &["-ar", "44100"], &["-c:v", "libx264"]),
        ("eac3.mp4", "eac3", &["-ac", "2", "-ar", "32000"], &["-c:v", "libx264"]),
        ("eac3-51.mkv", "eac3", &["-b:a", "640k"], &["-c:v", "libx264"]),
        ("ac3-51.ts", "ac3", levels, &["-c:v", "libx264"]),
        ("eac3-51.ts", "eac3", &[], &["-c:v", "libx264"]),
        ("ac3.avi", "ac3", &["-ac", "2"], &["-c:v", "libx264", "-bf", "0"]),
    ];
    let tones = "aevalsrc='0.3*sin(2800*t)|0.3*sin(4100*t)|0.2*sin(6100*t)|0.2*sin(300*t)|0.3*sin(7700*t*(1+t))|0.2*sin(9100*t)':c=5.1(side):s=48000:d=3";
    let mut n = 2000;
    let mut own = Vec::new();
    for (name, codec, sound, video) in files {
        let f = ff.path(name);
        ff.run(&[&["-v", "error", "-f", "lavfi", "-i", "testsrc2=size=160x96:rate=25:duration=3", "-f", "lavfi", "-i", tones, "-pix_fmt", "yuv420p", "-g", "25"][..], video, crate::decode::for_openh264(), &["-c:a", codec], sound, &[&f]].concat());
        own.push((name, f));
    }
    // Broadcasts and DVDs go from stereo to 5.1 and back: the output keeps the first's form.
    let (mut there, mut back) = (Vec::new(), Vec::new());
    for (i, layout) in ["stereo", "5.1(side)", "mono", "5.1(side)", "stereo"].into_iter().enumerate() {
        let f = ff.path(&format!("{i}.ac3"));
        ff.run(&["-v", "error", "-f", "lavfi", "-i", tones, "-t", "0.7", "-af", &format!("aformat=channel_layouts={layout}"), "-c:a", "ac3", "-b:a", "384k", &f]);
        let b = std::fs::read(&f).unwrap();
        there.extend_from_slice(&b);
        if i > 0 {
            back.extend_from_slice(&b);
        }
    }
    own.push(("changes.ac3", ff.file("changes.ac3", &there)));
    let f = ff.file("later.ac3", &back);
    let mkv = ff.path("changes.mkv");
    ff.run(&[&["-v", "error", "-f", "lavfi", "-i", "testsrc2=size=160x96:rate=25:duration=3", "-i", &f, "-c:v", "libx264", "-pix_fmt", "yuv420p"][..], crate::decode::for_openh264(), &["-c:a", "copy", &mkv]].concat());
    own.push(("changes.mkv", mkv));
    for (name, f) in &own {
        for preset in [Preset::Wav, Preset::Mp3, Preset::Mp4H264] {
            if name.ends_with(".ac3") && preset == Preset::Mp4H264 {
                continue;
            }
            compare(&ff, &case(name, preset, |_| {}), f, n);
            if name.starts_with("changes") {
                // FFmpeg starts counting the length anew at each change, and gives too much.
                let (a, b) = (ff.path("trim-ff.wav"), ff.path("trim-ours.wav"));
                let c = case(name, Preset::Wav, |o| (o.start, o.end) = (Some(1.6), Some(2.9)));
                run_ff(&ff, &captare_args(f, &a, &c.o));
                ours(f, &b, &c.o).unwrap();
                let data = |b: &[u8]| b.windows(4).position(|w| w == b"data").unwrap() + 8;
                let (a, b) = (std::fs::read(a).unwrap(), std::fs::read(b).unwrap());
                assert_eq!(a[22..24], b[22..24], "{name}: channels");
                assert_eq!((b.len() - data(&b)) / b[22] as usize / 2, 62_400, "{name}: length");
                // (FFmpeg's first frame lacks the half it shares with the one before.)
                let worst = a[data(&a)..].as_chunks::<2>().0.iter().zip(b[data(&b)..].as_chunks::<2>().0).take(9600).skip(1536).map(|(a, b)| i16::from_le_bytes(*a).abs_diff(i16::from_le_bytes(*b))).max().unwrap();
                assert!(worst <= 1, "{name}: {worst}");
                continue;
            }
            // (FFmpeg lands late in a .ts, and 12 ms late in this AVI: its sound then starts at
            // 1.312 s. Captare's starts at 1.3 s.)
            if !name.ends_with(".ts") && !name.ends_with(".avi") {
                compare(&ff, &case(name, preset, |o| (o.start, o.end) = (Some(1.3), Some(2.6))), f, n + 1);
            }
            n += 2;
        }
    }
}

/// The kinds of sound FFmpeg puts into each kind of file, sample by sample.
#[test]
fn every_sound_in_every_container_converts_as_ffmpeg() {
    let Some(ff) = ffmpeg() else { return };
    const PCM: [&str; 14] = ["pcm_u8", "pcm_s8", "pcm_s16le", "pcm_s16be", "pcm_s24le", "pcm_s24be", "pcm_s32le", "pcm_s32be", "pcm_f32le", "pcm_f32be", "pcm_f64le", "pcm_f64be", "pcm_alaw", "pcm_mulaw"];
    let (mut n, mut bad) = (0, Vec::new());
    for end in ["mp4", "mov", "mkv", "avi", "flv", "wav", "ts"] {
        for codec in PCM.into_iter().chain(["ac3", "eac3", "libopus", "flac", "libmp3lame", "mp2", "aac"]) {
            let f = ff.path(&format!("{codec}.{end}"));
            let picture: &[&str] = if end == "wav" { &[] } else { &["-f", "lavfi", "-i", "testsrc2=size=160x96:rate=25:duration=1", "-c:v", "libx264", "-pix_fmt", "yuv420p"] };
            let sound = "aevalsrc='0.3*sin(2800*t)|0.3*sin(4100*t*(1+t))':s=48000:d=1";
            let _ = std::fs::remove_file(&f);
            let video = picture.get(4..).unwrap_or_default();
            let made = std::process::Command::new(&ff.exe).args(["-v", "quiet", "-y"]).args(&picture[..picture.len().min(4)]).args(["-f", "lavfi", "-i", sound]).args(video).args(["-c:a", codec, &f]).status().unwrap();
            let theirs = ff.path("theirs.wav");
            // Captare decodes Opus with libopus, as FFmpeg does when asked: its own decoder ends
            // differently where the container doesn't say how much of the last frame is padding.
            let decoder: &[&str] = if codec == "libopus" { &["-c:a", "libopus"] } else { &[] };
            // (FFmpeg can't write them all, nor read all it writes: such sound in .ts is nothing it knows.)
            if !made.success() || !std::process::Command::new(&ff.exe).args(["-v", "quiet", "-y"]).args(decoder).args(["-i", &f, "-vn", "-c:a", "pcm_s16le", &theirs]).status().unwrap().success() {
                continue;
            }
            n += 1;
            let mine = ff.path("mine.wav");
            if let Err(e) = ours(&f, &mine, &Options::new(Preset::Wav)) {
                bad.push(format!("{end} {codec}: {e:#}"));
                continue;
            }
            let samples = |p: &str| -> Vec<i16> {
                let b = std::fs::read(p).unwrap();
                let at = b.windows(4).position(|w| w == b"data").unwrap() + 8;
                b[at..].as_chunks::<2>().0.iter().map(|s| i16::from_le_bytes(*s)).collect()
            };
            let (a, b) = (samples(&mine), samples(&theirs));
            let worst = a.iter().zip(&b).map(|(a, b)| a.abs_diff(*b)).max().unwrap_or(u16::MAX);
            // MP3 is the system's decoder's, which differs from FFmpeg's in the first frame only, by
            // up to 56 in 32768 (-55 dB): the encoder's padding, which an MP4 or Matroska file cuts.
            let first = if codec == "libmp3lame" { 1152 * 2 } else { 0 };
            let start = a.iter().zip(&b).take(first).map(|(a, b)| a.abs_diff(*b)).max().unwrap_or(0);
            let worst = if start <= 64 { a.iter().zip(&b).skip(first).map(|(a, b)| a.abs_diff(*b)).max().unwrap_or(u16::MAX) } else { worst };
            if a.len() != b.len() || worst > 12 {
                bad.push(format!("{end} {codec}: {} samples, FFmpeg {}, up to {worst} apart", a.len(), b.len()));
            }
        }
    }
    eprintln!("{n} files");
    assert!(n >= 70, "only {n} files");
    assert!(bad.is_empty(), "{} differ:\n{}", bad.len(), bad.join("\n"));
}

/// MPEG-1, MPEG-2 and Vorbis, which Captare decodes itself: what is made of them is the same as
/// with FFmpeg, whole and trimmed, interlaced, 4:2:2 and in DVD and broadcast streams too.
#[test]
fn mpeg_and_vorbis_sources_convert_as_ffmpeg() {
    let Some(ff) = ffmpeg() else { return };
    let film = &["-c:v", "mpeg2video", "-bf", "2", "-g", "12", "-b:v", "2M", "-pix_fmt", "yuv420p"][..];
    let interlaced = &["-vf", "interlace", "-flags", "+ilme+ildct", "-alternate_scan", "1", "-c:v", "mpeg2video", "-bf", "2", "-g", "12", "-b:v", "2M", "-pix_fmt", "yuv420p"][..];
    let wide = &["-c:v", "mpeg2video", "-intra_vlc", "1", "-g", "6", "-b:v", "4M", "-pix_fmt", "yuv422p"][..];
    let one = &["-c:v", "mpeg1video", "-bf", "2", "-g", "15", "-b:v", "1M", "-pix_fmt", "yuv420p"][..];
    let vp8 = &["-c:v", "libvpx", "-b:v", "500k", "-g", "20", "-pix_fmt", "yuv420p"][..];
    let files: [(&'static str, &[&str], &[&str]); 8] = [
        ("dvd.vob", film, &["-c:a", "ac3", "-ac", "6"]),
        ("film.mpg", interlaced, &["-c:a", "mp2"]),
        ("cast.ts", interlaced, &["-c:a", "mp2"]),
        ("one.mpg", one, &["-c:a", "mp2"]),
        ("wide.mkv", wide, &["-c:a", "libvorbis"]),
        ("one.mkv", one, &["-c:a", "libvorbis", "-ac", "6"]),
        ("vorbis.webm", vp8, &["-c:a", "libvorbis", "-ar", "44100"]),
        ("vorbis.ogg", &["-vn"], &["-c:a", "libvorbis"]),
    ];
    let mut n = 3000;
    for (name, video, sound) in files {
        let f = ff.path(name);
        let pictures = format!("testsrc2=size=160x96:rate={}:duration=3", if video == interlaced { 50 } else { 25 });
        ff.run(&[&["-v", "error", "-f", "lavfi", "-i", &pictures, "-f", "lavfi", "-i", "aevalsrc='0.3*sin(2800*t)|0.3*sin(4100*t*(1+t))':s=48000:d=3"][..], video, sound, &[&f]].concat());
        let matroska = name.ends_with(".mkv") || name.ends_with(".webm");
        for preset in [Preset::Mp4H264, Preset::Mp4H265, Preset::WebmVp9, Preset::Gif, Preset::Wav] {
            // (Neither FFmpeg nor Captare puts a DVD's six channels into Opus, and what two
            // builds of libopus make of Vorbis's six at this rate can't be compared.)
            if name.ends_with(".ogg") && preset != Preset::Wav || matches!(name, "dvd.vob" | "one.mkv") && preset == Preset::WebmVp9 {
                continue;
            }
            compare(&ff, &case(name, preset, |_| {}), &f, n);
            // (FFmpeg lands late in MPEG's own streams and then misses pictures.)
            let cut = case(name, preset, |o| (o.start, o.end) = (Some(1.3), Some(2.6)));
            if matroska && preset == Preset::Gif {
                compare(&ff, &cut, &f, n + 1);
            }
            // Matroska's times are whole milliseconds: FFmpeg's own sound starts some samples
            // earlier or later with the packet it lands on.
            if matroska && preset == Preset::Wav {
                let (a, b) = (ff.path("cut-ff.wav"), ff.path("cut-ours.wav"));
                run_ff(&ff, &captare_args(&f, &a, &cut.o));
                ours(&f, &b, &cut.o).unwrap();
                let read = |p: &str| ff.run(&["-v", "error", "-i", p, "-f", "s16le", "-"]).as_chunks::<2>().0.iter().map(|c| i16::from_le_bytes(*c)).collect::<Vec<_>>();
                let ((a, b), ch) = ((read(&a), read(&b)), if name == "one.mkv" { 6 } else { 2 });
                assert_eq!(a.len(), b.len(), "{name}");
                let off = |lag: usize, a: &[i16], b: &[i16]| a[lag * ch..].iter().zip(b).all(|(a, b)| a.abs_diff(*b) <= 1);
                let lag = (0..=24).find(|&l| off(l, &a, &b) || off(l, &b, &a));
                eprintln!("{name}: cut, {lag:?} samples from FFmpeg's");
                assert!(lag.is_some(), "{name}: another sound");
            }
            n += 2;
        }
    }
}

/// Recordings joined end to end, whose clock starts again in the middle.
#[test]
fn joined_recordings_convert_as_ffmpeg() {
    let Some(ff) = ffmpeg() else { return };
    let mut n = 4000;
    for (name, args) in [
        ("joined.ts", &["-c:v", "libx264", "-bf", "2", "-g", "25", "-c:a", "aac"][..]),
        ("joined.vob", &["-c:v", "mpeg2video", "-bf", "2", "-b:v", "2M", "-c:a", "ac3"]),
        ("joined.mpg", &["-c:v", "mpeg2video", "-bf", "2", "-b:v", "2M", "-c:a", "mp2", "-f", "vob"]),
    ] {
        let mut all = Vec::new();
        for (v, a) in [("3", "3"), ("2", "2"), ("3", "2.9")] {
            let f = ff.path(&format!("part-{name}"));
            ff.run(&[&["-v", "error", "-f", "lavfi", "-i", &format!("testsrc2=size=160x96:rate=25:duration={v}"), "-f", "lavfi", "-i", &format!("aevalsrc='0.3*sin(2800*t)|0.3*sin(4100*t*(1+t))':s=48000:d={a}"), "-pix_fmt", "yuv420p"][..], args, if name.ends_with(".ts") { crate::decode::for_openh264() } else { &[] }, &[&f]].concat());
            all.extend(std::fs::read(&f).unwrap());
        }
        let f = ff.file(name, &all);
        for preset in [Preset::Mp4H264, Preset::Mp4H265, Preset::WebmVp9, Preset::Gif, Preset::Wav] {
            compare(&ff, &case(name, preset, |_| {}), &f, n);
            n += 1;
        }
    }
}

/// The pixels' shape and the colours of sources only the system reads: wide pictures stay
/// wide, whichever way the file says it.
#[test]
fn pixel_shapes_are_kept_as_ffmpeg_keeps_them() {
    let Some(ff) = ffmpeg() else { return };
    let tagged = &["-color_primaries", "smpte170m", "-color_trc", "smpte170m", "-colorspace", "smpte170m"][..];
    let wide = &["-aspect", "16:9"][..];
    let files: &[(&'static str, &str, &[&str])] = &[
        ("h264.ts", "libx264", wide),
        ("h264-plain.ts", "libx264", &[]),
        ("h264-tags.ts", "libx264", tagged),
        ("hevc.ts", "libx265", wide),
        ("mpeg2.ts", "mpeg2video", wide),
        ("mpeg2.vob", "mpeg2video", &["-aspect", "4:3"]),
        ("mpeg2-tags.mpg", "mpeg2video", tagged),
        ("mpeg1.mpg", "mpeg1video", wide),
        ("mpeg4.avi", "mpeg4", wide),
        ("h264.avi", "libx264", wide),
        ("mpeg4.mkv", "mpeg4", wide),
        #[cfg(windows)]
        ("wmv.wmv", "wmv2", wide),
    ];
    let mut bad = Vec::new();
    for &(name, codec, more) in files {
        let f = ff.path(name);
        ff.run(&[&["-v", "error", "-f", "lavfi", "-i", "testsrc2=size=720x576:rate=25:duration=4", "-pix_fmt", "yuv420p", "-b:v", "3M", "-bf", "0", "-c:v", codec][..], if codec == "libx265" { &["-x265-params", "log-level=none"] } else { &[] }, more, &[&f]].concat());
        // What FFmpeg says of a file's pictures: colours and shape.
        let says = |f: &str| {
            let text = ff.run(&["-v", "error", "-i", f, "-map", "0:v", "-frames:v", "1", "-vf", "scale=iw:ih", "-f", "yuv4mpegpipe", "-strict", "-1", "-"]);
            let line = text.split(|b| *b == b'\n').next().unwrap();
            let line = String::from_utf8_lossy(line).into_owned();
            line.split(' ').find(|p| p.starts_with('A')).unwrap().to_string()
        };
        let ours_out = ff.path(&format!("ours-{name}.mp4"));
        let c = case(name, Preset::Mp4H264, |_| {});
        ours(&f, &ours_out, &c.o).unwrap();
        let ref_out = ff.path(&format!("ff-{name}.mp4"));
        run_ff(&ff, &captare_args(&f, &ref_out, &c.o));
        let facts = |f: &str| {
            let v = crate::play::VideoFacts::read(Path::new(f)).unwrap();
            (says(f), v.sar, crate::colour::stream_sar(&v.track, v.key.as_deref()), crate::colour::stream_tags(&v.track, v.key.as_deref(), v.tags), crate::colour::stream_colour(&v.track, v.key.as_deref()))
        };
        let (a, b) = (facts(&ours_out), facts(&ref_out));
        eprintln!("{name} ({}): {a:?}", says(&f));
        if a != b {
            bad.push(format!("{name}: {a:?}, FFmpeg {b:?}"));
        }
    }
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}

/// A video nothing here decodes is a clear error in every format with pictures, never a file
/// with the sound alone; its sound can still be taken out.
#[test]
fn undecodable_video_is_an_error() {
    let Some(ff) = ffmpeg() else { return };
    let clip = ["-v", "error", "-f", "lavfi", "-i", "testsrc2=size=160x96:rate=25:duration=1", "-f", "lavfi", "-i", "sine=duration=1", "-pix_fmt", "yuv420p"];
    for (name, codec, args) in [
        ("a.mp4", "h264", &["-c:v", "libx264", "-c:a", "aac"][..]),
        ("a.avi", "h264", &["-c:v", "libx264", "-bf", "0", "-c:a", "pcm_s16le"]),
        ("a.ts", "h264", &["-c:v", "libx264", "-c:a", "aac"]),
        ("a.mpg", "h264", &["-c:v", "libx264", "-c:a", "mp2", "-f", "vob"]),
        ("a.flv", "h264", &["-c:v", "libx264", "-c:a", "aac"]),
        #[cfg(windows)]
        ("a.ogv", "theora", &["-c:v", "libtheora", "-c:a", "libvorbis"]),
        ("silent.mp4", "h264", &["-an", "-c:v", "libx264"]),
        ("silent.ts", "h264", &["-an", "-c:v", "libx264"]),
    ] {
        let f = ff.path(name);
        ff.run(&[&clip[..], args, &[&f]].concat());
        crate::decode::lacking::without("h264,mpeg4,theora", || {
            for preset in [Preset::Mp4H264, Preset::Mp4H265, Preset::WebmVp9, Preset::WebmAv1, Preset::Gif, Preset::Webp, Preset::Apng] {
                let out = ff.path("out");
                let e = ours(&f, &out, &Options::new(preset)).expect_err(&format!("{name} to {preset:?}"));
                let text = format!("{e:#}");
                assert!(e.is::<UndecodableVideo>() && text.contains(name) && text.contains(&format!("can't decode its video ({codec})")), "{name} to {preset:?}: {text}");
                assert!(!Path::new(&out).exists(), "{name} to {preset:?}: a file was left");
            }
            for e in [crate::play::picture_at(Path::new(&f), 0.0, 64).unwrap_err(), crate::play::pictures(Path::new(&f), 0.0, (64, 48), 10.0, &AtomicBool::new(false), &mut |_| true).unwrap_err()] {
                assert!(format!("{e:#}").contains("can't decode its video"), "{name}: {e:#}");
            }
            if !name.starts_with("silent") {
                let wav = ff.path("sound.wav");
                ours(&f, &wav, &Options::new(Preset::Wav)).unwrap_or_else(|e| panic!("{name} to WAV: {e:#}"));
                assert!(std::fs::metadata(&wav).unwrap().len() > 40_000, "{name}: no sound");
            }
        });
    }
}

/// Sound nothing here decodes stops every conversion that would lose it, names the format and
/// leaves no file; a format without sound is made all the same.
#[test]
fn undecodable_sound_is_an_error() {
    let Some(ff) = ffmpeg() else { return };
    let clip = ["-v", "error", "-f", "lavfi", "-i", "testsrc2=size=160x96:rate=25:duration=1", "-f", "lavfi", "-i", "sine=duration=1:sample_rate=48000", "-ac", "2", "-strict", "-2", "-pix_fmt", "yuv420p"];
    for (name, codec, args) in [
        ("a.mkv", "dts", &["-c:v", "libx264", "-c:a", "dca"][..]),
        ("a.mp4", "dts", &["-c:v", "libx264", "-c:a", "dca"]),
        ("a.ts", "dts", &["-c:v", "libx264", "-c:a", "dca"]),
        ("a.avi", "dts", &["-c:v", "mpeg4", "-c:a", "dca"]),
        ("b.mkv", "truehd", &["-c:v", "libx264", "-c:a", "truehd"]),
        ("c.mkv", "mp3", &["-c:v", "libx264", "-c:a", "libmp3lame"]),
        ("b.ts", "mp2", &["-c:v", "libx264", "-c:a", "mp2"]),
        ("b.mpg", "mp2", &["-c:v", "mpeg2video", "-c:a", "mp2"]),
        ("b.avi", "mp3", &["-c:v", "mpeg4", "-c:a", "libmp3lame"]),
        ("d.mka", "dts", &["-vn", "-c:a", "dca"]),
    ] {
        let f = ff.path(name);
        ff.run(&[&clip[..], args, &[&f]].concat());
        crate::decode::lacking::without("dts,truehd,mp2,mp3", || {
            for preset in [Preset::Mp4H264, Preset::Mp4H265, Preset::WebmVp9, Preset::WebmAv1, Preset::Mp3, Preset::Wav, Preset::Opus] {
                let out = ff.path("out");
                let e = ours(&f, &out, &Options::new(preset)).expect_err(&format!("{name} to {preset:?}"));
                let text = format!("{e:#}");
                assert!(text.contains(name) && text.contains(&format!("can't decode its sound ({codec})")), "{name} to {preset:?}: {text}");
                assert!(!Path::new(&out).exists(), "{name} to {preset:?}: a file was left");
            }
            let e = crate::play::sound(Path::new(&f), 0.0, &AtomicBool::new(false), &mut Vec::new()).unwrap_err();
            assert!(format!("{e:#}").contains(&format!("can't decode its sound ({codec})")), "{name}: {e:#}");
            if name != "d.mka" {
                let gif = ff.path("a.gif");
                ours(&f, &gif, &Options::new(Preset::Gif)).unwrap_or_else(|e| panic!("{name} to GIF: {e:#}"));
                assert!(crate::play::picture_at(Path::new(&f), 0.0, 64).unwrap().is_some(), "{name}: no thumbnail");
            }
        });
    }
}

/// Formats Windows' decoders take and then fail on say so as well; nothing is written.
#[cfg(windows)]
#[test]
fn video_that_fails_at_the_first_picture_is_a_clear_error() {
    let Some(ff) = ffmpeg() else { return };
    let f = ff.path("ten.mp4");
    ff.run(&["-v", "error", "-f", "lavfi", "-i", "testsrc2=size=160x96:rate=25:duration=1", "-f", "lavfi", "-i", "sine=duration=1", "-c:v", "libx264", "-pix_fmt", "yuv420p10le", "-c:a", "aac", &f]);
    let out = ff.path("out.mp4");
    let e = ours(&f, &out, &Options::new(Preset::Mp4H264)).unwrap_err();
    assert!(format!("{e:#}").contains("ten.mp4: this computer can't decode its video (h264)"), "{e:#}");
    assert!(!Path::new(&out).exists());
}

/// Converts the files in `CAPTARE_TEST_FILES` (`in|out;...`) from 0.5 to 1.4 seconds.
#[test]
#[ignore = "needs files"]
fn given_files() {
    for f in std::env::var("CAPTARE_TEST_FILES").unwrap_or_default().split(';').filter(|f| !f.is_empty()) {
        let (i, out) = f.split_once('|').unwrap();
        let mut o = Options::new(Preset::Wav);
        if out.ends_with(".webm") {
            o = Options::new(Preset::WebmVp9);
        } else if out.ends_with(".mp4") {
            o = Options::new(Preset::Mp4H264);
        } else if !out.contains("whole") {
            (o.start, o.end) = (Some(0.5), Some(1.4));
        }
        ours(i, out, &o).unwrap();
    }
}

/// Cuts of `f`, whose edit lists hide pictures: FFmpeg's `-c copy` and Captare's own trim, both
/// on and off a key frame, at the end, at both; a trim of a trim; two trims joined; edits of
/// several parts. (MOV and MP4; the files are beside `f`.)
pub(crate) fn cuts(ff: &RefFfmpeg, f: &str) -> Vec<String> {
    let (stem, ext) = f.rsplit_once('.').unwrap();
    let mut all = vec![f.to_string()];
    for (name, at) in [("start", &["-ss", "1.3"][..]), ("key", &["-ss", "1.2"]), ("end", &["-t", "1.7"]), ("both", &["-ss", "0.7", "-t", "1.5"])] {
        let out = format!("{stem}-ff-{name}.{ext}");
        ff.run(&[&["-v", "error"][..], at, &["-i", f, "-map", "0", "-c", "copy", &out]].concat());
        all.push(out);
    }
    let stop = AtomicBool::new(false);
    for (name, from, to) in [("start", 1.3, 3.0), ("key", 1.2, 3.0), ("end", 0.0, 1.7), ("both", 0.7, 2.2)] {
        let out = format!("{stem}-trim-{name}.{ext}");
        crate::remux::trim(Path::new(f), Path::new(&out), from, to, &stop).unwrap();
        all.push(out);
    }
    let (first, second) = (format!("{stem}-ff-both.{ext}"), format!("{stem}-ff-start.{ext}"));
    let out = format!("{stem}-retrim.{ext}");
    crate::remux::trim(Path::new(&second), Path::new(&out), 0.3, 1.2, &stop).unwrap();
    all.push(out);
    let out = format!("{stem}-joined.{ext}");
    crate::remux::join(&[first.into(), second.into()], Path::new(&out), &stop).unwrap();
    all.push(out);
    for (name, edits) in [("parts", &[(0.6, 1.4), (0.52, 2.2), (0.8, 0.3)][..]), ("late", &[(0.5, 1.32)])] {
        let out = format!("{stem}-{name}.{ext}");
        std::fs::copy(f, &out).unwrap();
        edited(&out, edits);
        all.push(out);
    }
    all
}

/// Three seconds at 25 pictures a second in MP4 or MOV, with and without B-frames and sound,
/// one key frame or one every 12 pictures.
pub(crate) fn edit_sources(ff: &RefFfmpeg) -> Vec<String> {
    let mut all = Vec::new();
    for (name, args, sound) in [
        ("h264b.mp4", &["-c:v", "libx264", "-bf", "2", "-g", "250"][..], true),
        ("silent-h264.mp4", &["-c:v", "libx264", "-bf", "0", "-g", "250"], false),
        ("h264g12.mov", &["-c:v", "libx264", "-bf", "2", "-g", "12"], true),
        ("hevc.mp4", &["-c:v", "libx265", "-tag:v", "hvc1", "-x265-params", "log-level=none:keyint=250"], true),
        ("hevcg12.mov", &["-c:v", "libx265", "-tag:v", "hvc1", "-x265-params", "log-level=none:keyint=12:min-keyint=12"], true),
        ("av1.mp4", &["-c:v", "libaom-av1", "-cpu-used", "8", "-g", "250"], true),
        ("vp9.mp4", &["-c:v", "libvpx-vp9", "-deadline", "realtime", "-cpu-used", "8", "-g", "250"], true),
    ] {
        let f = ff.path(name);
        let mut a = vec!["-v", "error", "-f", "lavfi", "-i", "testsrc2=size=160x96:rate=25:duration=3"];
        if sound {
            a.extend(["-f", "lavfi", "-i", "aevalsrc='0.3*sin(2800*t)|0.3*sin(4100*t*(1+t))':s=48000:d=3", "-c:a", "aac"]);
        }
        a.extend(["-pix_fmt", "yuv420p"]);
        a.extend(args);
        if args.contains(&"libx264") {
            a.extend(crate::decode::for_openh264());
        }
        a.push(&f);
        ff.run(&a);
        all.push(f);
    }
    all
}

/// The source's pictures that two of the files of [`cuts`] show. FFmpeg loses some of them: HEVC
/// pictures that count on from one clip or part to the next ("Duplicate POC in a sequence").
pub(crate) fn wanted_of_open_gops(name: &str) -> Option<Vec<usize>> {
    match name {
        "hevcg12-joined.mov" => Some((12..57).chain(36..75).collect()),
        "hevcg12-parts.mov" => Some((33..48).chain(53..66).chain(6..26).collect()),
        _ => None,
    }
}

/// The converted file has pictures of `wanted` only, in that order, and not fewer than FFmpeg's.
fn compare_to_source(ff: &RefFfmpeg, c: &Case, input: &str, source: &str, wanted: &[usize]) {
    let (got, want) = (ff.path("ours.mkv"), ff.path("theirs.mkv"));
    let o = Options { quality: 12, ..c.o.clone() };
    convert(Path::new(input), Path::new(&got), &o, &mut |_| {}, &AtomicBool::new(false)).unwrap();
    let cut: Vec<String> = match (o.start, o.end) {
        (Some(s), Some(e)) => vec!["-ss".into(), s.to_string(), "-to".into(), e.to_string()],
        _ => Vec::new(),
    };
    ff.run(&[&["-v", "error"][..], &cut.iter().map(String::as_str).collect::<Vec<_>>(), &["-i", input, "-an", "-fps_mode", "passthrough", "-c:v", "ffv1", &want]].concat());
    let all = |f: &str| ff.run(&["-v", "error", "-i", f, "-map", "0:v", "-fps_mode", "passthrough", "-f", "rawvideo", "-pix_fmt", "rgb24", "-"]);
    let (original, size) = (all(source), 160 * 96 * 3);
    let shown = all(&got);
    let far = |a: &[u8], b: &[u8]| a.iter().zip(b).map(|(a, b)| a.abs_diff(*b) as u64).sum::<u64>();
    let mut left = wanted.iter();
    for (n, p) in shown.chunks_exact(size).enumerate() {
        let (which, off) = original.chunks_exact(size).map(|q| far(p, q)).enumerate().min_by_key(|(_, d)| *d).unwrap();
        assert!(off < size as u64 * 8, "{}: picture {n} is damaged ({off})", c.input);
        assert!(left.any(|w| *w == which), "{}: picture {n} is the source's {which}", c.input);
    }
    let (n, least) = (shown.len() / size, all(&want).len() / size);
    assert!(n >= least, "{}: {n} pictures, FFmpeg's {least}", c.input);
}

/// What an edit list hides stays hidden in every conversion, and the sound stays with the
/// pictures: a trimmed MP4 or MOV gives what FFmpeg makes of it, with and without a cut on top.
#[test]
fn trimmed_files_convert_as_ffmpeg() {
    let Some(ff) = ffmpeg() else { return };
    let only = std::env::var("CAPTARE_CONVERT_CASE").unwrap_or_default();
    let presets = [Preset::Mp4H264, Preset::WebmVp9, Preset::Gif, Preset::Mp4H265, Preset::WebmAv1, Preset::Webp, Preset::Apng, Preset::Wav, Preset::Mp3, Preset::Opus];
    let (mut bad, mut n) = (Vec::new(), 0);
    for source in edit_sources(&ff) {
        for f in cuts(&ff, &source) {
            let name: &'static str = Box::leak(Path::new(&f).file_name().unwrap().to_string_lossy().into_owned().into_boxed_str());
            let silent = name.starts_with("silent");
            // Every file as it is and cut again; every preset on one file of each kind.
            let all = name.starts_with("h264b-") || name.ends_with("-ff-start.mov");
            let mut cases = vec![case(name, Preset::Mp4H264, |_| {}), case(name, presets[1 + n % 2], |o| (o.start, o.end) = (Some(0.22), Some(0.9)))];
            cases.extend(presets[1..].iter().filter(|p| all && (p.video() || !silent)).map(|p| case(name, *p, |o| o.end = (n % 2 == 1).then_some(0.8))));
            for mut c in cases {
                n += 1;
                c.no_language = c.o.preset == Preset::Opus;
                let what = format!("{name} {} {:?} {:?}", c.o.preset.name(), c.o.start, c.o.end);
                if !what.contains(&only) {
                    continue;
                }
                let test = || match wanted_of_open_gops(name) {
                    Some(wanted) => compare_to_source(&ff, &c, &f, &source, &wanted),
                    None => compare(&ff, &c, &f, 1000 + n),
                };
                if let Err(e) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(test)) {
                    let e = e.downcast_ref::<String>().cloned().or(e.downcast_ref::<&str>().map(|s| s.to_string())).unwrap_or_default();
                    bad.push(format!("{what}: {}", e.lines().take(4).collect::<Vec<_>>().join(" / ").chars().take(260).collect::<String>()));
                }
            }
        }
    }
    assert!(bad.is_empty(), "{} of {n} differ:\n{}", bad.len(), bad.join("\n"));
}

/// Sound that stops for a while goes on at its own time: it stays with the pictures.
#[test]
fn holes_in_the_sound_stay() {
    let Some(ff) = ffmpeg() else { return };
    for (name, codec) in [("hole.mp4", "aac"), ("hole.mkv", "aac"), ("hole_opus.webm", "libopus"), ("hole_flac.mkv", "flac"), ("hole_pcm.mkv", "pcm_s16le"), ("hole_vorbis.mkv", "libvorbis")] {
        let f = ff.path(name);
        let video: &[&str] = if name.ends_with(".webm") { &["-c:v", "libvpx-vp9", "-deadline", "realtime", "-cpu-used", "8"] } else { &["-c:v", "libx265", "-x265-params", "log-level=none"] };
        ff.run(&[&["-v", "error", "-f", "lavfi", "-i", "testsrc2=size=160x96:rate=25:duration=3", "-f", "lavfi", "-i", "aevalsrc='0.3*sin(2800*t)|0.3*sin(4100*t*(1+t))':s=48000:d=3", "-af", "aselect='not(between(t,1,1.6))'", "-pix_fmt", "yuv420p", "-c:a", codec], video, &[&f]].concat());
        for (i, p) in [Preset::Mp4H264, Preset::WebmVp9].into_iter().enumerate() {
            compare(&ff, &case(name, p, |_| {}), &f, 2000 + i);
            compare(&ff, &case(name, p, |o| (o.start, o.end) = (Some(0.5), Some(2.4))), &f, 2010 + i);
        }
    }
}
