//! The converter against the reference ffmpeg running Captare's own command line on the
//! same inputs.
//!
//! Rust port of FFmpeg (LGPL-2.1-or-later), see NOTICE.

use super::*;
use crate::filter::reftool::{RefFfmpeg, ffmpeg};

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

/// Whether `file`'s sound is AAC that this system decodes to 16-bit samples.
fn aac_in_16_bits(file: &str) -> bool {
    #[cfg(target_os = "linux")]
    if crate::decode::aac_in_16_bits() {
        return crate::demux::any::Demuxer::open(std::path::Path::new(file))
            .ok()
            .flatten()
            .is_some_and(|d| d.tracks().iter().any(|t| matches!(t.codec, crate::types::Codec::Aac)));
    }
    let _ = file;
    false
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
    let make: [(&str, Vec<&str>); 9] = [
        // H.264 + AAC in MP4, B-frames.
        ("h264.mp4", vec!["-f", "lavfi", "-i", "testsrc2=size=320x240:rate=25:duration=4", "-f", "lavfi", "-i", "sine=frequency=440:sample_rate=44100:duration=4", "-c:v", "libx264", "-bf", "3", "-g", "12", "-pix_fmt", "yuv420p", "-c:a", "aac", "-b:a", "160k", "-ac", "2"]),
        // VP9 + Opus in WebM, odd size, NTSC rate.
        ("vp9.webm", vec!["-f", "lavfi", "-i", "testsrc2=size=320x180:rate=30000/1001:duration=3", "-f", "lavfi", "-i", "sine=frequency=300:sample_rate=48000:duration=3", "-vf", "scale=321:181,setsar=1", "-c:v", "libvpx-vp9", "-g", "15", "-pix_fmt", "yuv420p", "-b:v", "0", "-crf", "30", "-c:a", "libopus", "-b:a", "128k", "-ac", "2"]),
        // An animated GIF.
        ("anim.gif", vec!["-f", "lavfi", "-i", "testsrc2=size=160x120:rate=10:duration=2", "-vf", "scale=161:121", "-loop", "0"]),
        // Sound only.
        ("tone.wav", vec!["-f", "lavfi", "-i", "sine=frequency=500:sample_rate=44100:duration=3", "-ac", "2", "-c:a", "pcm_s16le"]),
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
}

fn case(input: &'static str, preset: Preset, f: impl FnOnce(&mut Options)) -> Case {
    let mut o = Options::new(preset);
    f(&mut o);
    Case { input, o }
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
    let mut args = captare_args(input, &want, &c.o);
    if aac_in_16_bits(input) && c.o.preset.audio() {
        // The system decodes AAC to 16-bit samples (faad): the reference is given the same
        // samples (FFmpeg's decode, rounded to 16 bits), as that is what reaches the encoder.
        args.splice(args.len() - 1..args.len() - 1, ["-af", "aformat=sample_fmts=s16"].map(String::from));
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
    let t0 = std::time::Instant::now();
    ours(input, &got, &c.o).unwrap_or_else(|e| panic!("case {idx} {:?}: {e:#}", c.o));
    let ms = t0.elapsed().as_millis();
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
    let has_audio = c.o.preset.audio() && !matches!(c.input, "anim.gif" | "sar.mp4" | "bt709.mp4" | "tags.webm" | "vui.mp4");
    if has_audio {
        let (sw, sg) = (sound(ff, &want), sound(ff, &got));
        let s = snr(&sw, &sg);
        let identical_pkts = if ext == "wav" { None } else { Some(packets(ff, &want, "0:a") == packets(ff, &got, "0:a")) };
        notes.push(format!("sound {} vs {} samples, SNR vs ffmpeg {s:.1} dB{}", sg.len(), sw.len(), match identical_pkts {
            Some(true) => ", packets identical",
            Some(false) => ", packets differ",
            None => "",
        }));
        assert_eq!(sw.len(), sg.len(), "{label}: sound length");
        assert!(s >= 30.0, "{label}: SNR {s:.1}");
        if has_video {
            // A/V sync: the sound's first packet time equals ffmpeg's.
            let first = |f: &str| packets(ff, f, "0:a").first().map(|l| l.splitn(3, ',').take(2).collect::<Vec<_>>().join(",")).unwrap_or_default();
            assert_eq!(first(&want), first(&got), "{label}: first sound packet");
        }
    }
    assert_eq!(dw, dg, "{label}: duration / start");
    let (lw, lg) = (stream_lines(&want), stream_lines(&got));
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
    ];
    for (i, c) in cases.iter().enumerate() {
        if only.as_deref().is_some_and(|o| o.split(',').all(|n| n.parse::<usize>().ok() != Some(i))) {
            continue;
        }
        compare(&ff, c, &path(c.input), i);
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
