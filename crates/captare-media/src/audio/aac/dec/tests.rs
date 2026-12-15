//! Decoder tests. Against the reference ffmpeg (env `CAPTARE_REF_FFMPEG`): files it encodes
//! here, and FFmpeg's FATE conformance samples from the directory in `CAPTARE_FATE_AAC`
//! (also remuxed so that SBR / PS are only found in the stream), compared bit for bit with
//! `-cpuflags 0` output (plain C), the difference to its default (SIMD) output reported.
//! Without ffmpeg: tables, round trips through the crate's encoder and corrupted input
//! (never a panic, never a hang; with the FATE SBR / PS samples when they are there).

use std::path::Path;
use std::time::{Duration, Instant};

use super::super::AacEncoder;
use super::super::tables::{SWB_OFFSET_1024, TNS_MAX_BANDS_1024, TNS_MAX_BANDS_128};
use super::tables::{PRED_SFB_MAX, tables};
use super::{AacDecoder, MAX_PREDICTORS, ps, sbr};
use crate::demux::any::Demuxer;
use crate::filter::reftool::{self, RefFfmpeg};

fn f32s(b: &[u8]) -> Vec<f32> {
    b.as_chunks::<4>().0.iter().map(|c| f32::from_le_bytes(*c)).collect()
}

/// How two outputs differ.
struct Diff {
    /// First sample whose value differs (not only the sign of a zero).
    first: Option<usize>,
    /// Largest absolute difference.
    max: f32,
    /// Samples that are +0 on one side and -0 on the other.
    zero_signs: usize,
    same_len: bool,
}

impl Diff {
    fn new(a: &[f32], b: &[f32]) -> Diff {
        let mut d = Diff { first: None, max: 0.0, zero_signs: 0, same_len: a.len() == b.len() };
        for (i, (x, y)) in a.iter().zip(b).enumerate() {
            if x.to_bits() == y.to_bits() {
                continue;
            }
            if *x == 0.0 && *y == 0.0 {
                d.zero_signs += 1;
            } else {
                d.first.get_or_insert(i);
                d.max = d.max.max((x - y).abs());
            }
        }
        d
    }

    /// Bit for bit, the sign of zeros included.
    fn equal(&self) -> bool {
        self.first.is_none() && self.zero_signs == 0 && self.same_len
    }

    fn describe(&self, ch: usize) -> String {
        match (self.equal(), self.zero_signs) {
            (true, _) => "exact".to_string(),
            (false, _) if self.first.is_none() && self.same_len => format!("DIFF: {} zero signs", self.zero_signs),
            (false, _) => format!("DIFF at {:?} max {:e}", self.first.map(|i| i / ch), self.max),
        }
    }
}

/// The ADTS frames of a raw .aac file, as FFmpeg's aac demuxer gives them.
fn adts_frames(b: &[u8]) -> Vec<&[u8]> {
    let mut out = Vec::new();
    let mut i = 0;
    while i + 7 <= b.len() {
        if b[i] != 0xFF || b[i + 1] & 0xF0 != 0xF0 {
            break;
        }
        let len = ((b[i + 3] as usize & 3) << 11) | (b[i + 4] as usize) << 3 | (b[i + 5] as usize) >> 5;
        if len < 7 || i + len > b.len() {
            break;
        }
        out.push(&b[i..i + len]);
        i += len;
    }
    out
}

/// What the decoder makes of a file: (raw output of every packet, output trimmed as FFmpeg
/// trims it, sample rate, channels).
fn decode_file(path: &Path) -> Result<(Vec<f32>, Vec<f32>, u32, u16), String> {
    if path.extension().is_some_and(|e| e == "aac") {
        let data = std::fs::read(path).map_err(|e| e.to_string())?;
        let frames = adts_frames(&data);
        let first = frames.first().ok_or("no ADTS frames")?;
        let rate = super::SAMPLE_RATES[(first[2] as usize >> 2) & 15];
        let chcfg = ((first[2] as usize & 1) << 2) | (first[3] as usize >> 6);
        let ch = super::MPEG4AUDIO_CHANNELS[chcfg] as u16;
        let mut dec = AacDecoder::from_params(rate, ch).map_err(|e| e.to_string())?;
        let mut raw = Vec::new();
        for f in frames {
            if let Ok(s) = dec.decode(f) {
                raw.extend(s);
            }
        }
        return Ok((raw.clone(), raw, dec.sample_rate(), dec.channels()));
    }
    let mut demux = Demuxer::open_known(path).map_err(|e| e.to_string())?;
    let (track, tb, asc) = demux.tracks().iter().enumerate().find(|(_, t)| t.is_audio()).map(|(i, t)| (i, t.time_base, t.extradata.clone())).ok_or("no audio track")?;
    let mut dec = AacDecoder::new(&asc).map_err(|e| format!("{e:#}"))?;
    // FFmpeg's trimming of MP4 audio (as crate::decode::AudioTrim does it): the samples
    // before time 0 (edit list) at the start, the last packet's discard padding at the end
    let mut skip: Option<usize> = None;
    let mut cap: Option<usize> = None;
    let mut raw = Vec::new();
    while let Some((p, discard)) = demux.next().map_err(|e| e.to_string())? {
        if p.track != track {
            continue;
        }
        let Ok(s) = dec.decode(&p.data) else { continue };
        if s.is_empty() {
            continue;
        }
        let time = p.pts as f64 * tb.num as f64 / tb.den as f64;
        let sk = *skip.get_or_insert(if time < 0.0 { (-time * dec.sample_rate() as f64).round() as usize } else { 0 });
        raw.extend_from_slice(&s);
        if discard > 0 {
            // the channels as of this frame (implicit PS makes mono stereo in the first)
            cap = Some((raw.len() / dec.channels().max(1) as usize).saturating_sub(sk + discard as usize));
        }
    }
    let ch = dec.channels().max(1) as usize;
    let start = (skip.unwrap_or(0) * ch).min(raw.len());
    let mut trimmed = raw[start..].to_vec();
    if let Some(cap) = cap {
        trimmed.truncate(cap * ch);
    }
    Ok((raw, trimmed, dec.sample_rate(), dec.channels()))
}

/// Compares one file with the reference; the report line and whether it matched (bit for
/// bit, signed zeros aside).
fn compare(ff: &RefFfmpeg, path: &str) -> (String, bool) {
    let name = Path::new(path).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let (raw, trimmed, rate, ch) = match decode_file(Path::new(path)) {
        Ok(v) => v,
        Err(e) => return (format!("{name}: decoder error {e}"), false),
    };
    let untrimmed = ["-ignore_editlist", "1", "-flags2", "skip_manual"];
    let reference = |cpuflags: bool, keep: bool| {
        let mut a: Vec<&str> = Vec::new();
        if cpuflags {
            a.extend(["-cpuflags", "0"]);
        }
        if keep && !path.ends_with(".aac") {
            a.extend(untrimmed);
        }
        a.extend(["-i", path, "-map", "0:a:0", "-f", "f32le", "-"]);
        f32s(&ff.run(&a))
    };
    let c_raw = reference(true, true);
    let c_trim = reference(true, false);
    let d_raw = reference(false, true);
    let r = Diff::new(&raw, &c_raw);
    let t = Diff::new(&trimmed, &c_trim);
    let simd_max = Diff::new(&raw, &d_raw).max;
    let exact = r.equal() && t.equal();
    let c = ch.max(1) as usize;
    let line = format!(
        "{name}: {rate} Hz {ch} ch, {} samples: raw {} (ref {}{}), trimmed {} (ref {}{}); vs default SIMD max {simd_max:e}",
        raw.len() / c,
        r.describe(c),
        c_raw.len() / c,
        if r.same_len { "" } else { ", length differs" },
        t.describe(c),
        c_trim.len() / c,
        if t.same_len { "" } else { ", length differs" },
    );
    (line, exact)
}

/// (file name, ffmpeg arguments before the output name) of the files encoded for the test.
const GENERATED: &[(&str, &str)] = &[
    ("lc_stereo_44k_128k.m4a", "-f lavfi -i sine=f=440:r=44100:d=2 -f lavfi -i anoisesrc=r=44100:d=2:a=0.2 -filter_complex [0][1]amerge=inputs=2 -c:a aac -b:a 128k"),
    ("lc_mono_8k_16k.m4a", "-f lavfi -i anoisesrc=r=8000:d=2:a=0.3:c=pink -c:a aac -b:a 16k"),
    ("lc_51_48k_320k.mp4", "-f lavfi -i aevalsrc=sin(440*t)*0.3|sin(550*t)*0.3|sin(660*t)*0.3|0.1*random(0)|0.2*sin(220*t)|sin(330*t*t)*0.3:s=48000:d=2:c=5.1 -c:a aac -b:a 320k"),
    ("lc_tools_32k.m4a", "-f lavfi -i aevalsrc=0.5*sin(1000*t)*gte(mod(t\\,0.25)\\,0.2)|0.45*sin(1000*t)*gte(mod(t\\,0.25)\\,0.2)+0.05*random(1):s=32000:d=2 -c:a aac -b:a 64k -aac_is 1 -aac_ms 1 -aac_pns 1 -aac_tns 1"),
    ("lc_twoloop_22k.aac", "-f lavfi -i anoisesrc=r=22050:d=2:a=0.5:c=brown -ac 2 -c:a aac -aac_coder twoloop -b:a 48k"),
];

/// The FATE conformance samples. al04sf_48 has 960-sample frames; the SBR / PS ones are in
/// [`FATE_SBR`].
const FATE: &[&str] = &["al04_44", "al04sf_48", "al05_44", "al06_44", "al07_96", "al15_44", "al17_44", "al18_44", "am00_88", "am05_44", "ap05_48"];

/// The FATE samples with SBR (and PS in the ps ones; fsaac48 is downsampled SBR: the core
/// at 48 kHz, SBR at 96 kHz output at 48 kHz).
const FATE_SBR: &[&str] = &["al_sbr_ps_04_new", "al_sbr_ps_06_new", "al_sbr_cm_48_2", "al_sbr_cm_48_5.1", "al_sbr_sr_48_2_fsaac48"];

#[test]
fn matches_reference_ffmpeg() {
    let Some(ff) = reftool::ffmpeg() else { return };
    let mut failed = Vec::new();
    for (name, args) in GENERATED {
        let out = ff.path(name);
        let mut a: Vec<&str> = args.split(' ').collect();
        a.extend(["-strict", "-2", &out]);
        let log = std::process::Command::new(std::env::var_os("CAPTARE_REF_FFMPEG").unwrap_or_else(|| "ffmpeg".into()))
            .args(["-hide_banner", "-nostdin", "-y", "-v", "error"])
            .args(&a)
            .output()
            .expect("run ffmpeg");
        if !log.status.success() {
            eprintln!("{name}: not encoded ({}), skipped", String::from_utf8_lossy(&log.stderr).trim());
            continue;
        }
        let (line, exact) = compare(&ff, &out);
        eprintln!("{line}");
        if !exact {
            failed.push(line);
        }
    }
    if let Some(dir) = std::env::var_os("CAPTARE_FATE_AAC") {
        for name in FATE.iter().chain(FATE_SBR) {
            let p = Path::new(&dir).join(format!("{name}.mp4"));
            if !p.exists() {
                eprintln!("{name}: not in CAPTARE_FATE_AAC, skipped");
                continue;
            }
            let (line, exact) = compare(&ff, &p.to_string_lossy());
            eprintln!("FATE {line}");
            if !exact {
                failed.push(line);
            }
        }
    } else {
        eprintln!("CAPTARE_FATE_AAC not set: FATE samples skipped");
    }
    // a wider set made outside the test (other encoders, every layout and rate)
    if let Some(dir) = std::env::var_os("CAPTARE_AAC_DEC_DIR") {
        let mut files: Vec<_> = std::fs::read_dir(&dir).map(|d| d.flatten().map(|e| e.path()).collect()).unwrap_or_default();
        files.retain(|p| p.extension().is_some_and(|e| e == "m4a" || e == "mp4" || e == "aac"));
        files.sort();
        for p in files {
            let (line, exact) = compare(&ff, &p.to_string_lossy());
            eprintln!("DIR {line}");
            if !exact {
                failed.push(line);
            }
        }
    }
    assert!(failed.is_empty(), "not bit-exact with ffmpeg -cpuflags 0:\n{}", failed.join("\n"));
}

/// 960-sample frames beyond al04sf_48: no encoder at hand writes them, so the files in
/// `CAPTARE_AAC_DEC_DIR_960` are 1024-sample streams whose AudioSpecificConfig got
/// frameLengthFlag set (same raw data blocks read with the 960 / 120 band tables and
/// transforms). Their spectral data no longer fits the bands, so FFmpeg rejects many frames
/// ("exceeds limit", invalid codebooks): the decoder must drop exactly the frames FFmpeg drops
/// and decode the rest bit for bit. Compared untrimmed (the containers' timestamps assume
/// 1024), ffmpeg's exit status ignored.
///
/// AAC-LTP with 960-sample frames has no fixed reference: FFmpeg's `update_ltp` copies 1024
/// samples of the channel's output where a frame holds 960, so the last 64 come from the
/// frame buffer's previous contents (the buffer pool), and ffmpeg's own output for such a
/// stream changes with unrelated options (`-threads 1`, `-af anull`). Those files are
/// reported, not asserted.
#[test]
fn matches_reference_ffmpeg_960_relabelled() {
    let Some(dir) = std::env::var_os("CAPTARE_AAC_DEC_DIR_960") else { return };
    let Some(_) = reftool::ffmpeg() else { return };
    let exe = std::env::var_os("CAPTARE_REF_FFMPEG").unwrap_or_else(|| "ffmpeg".into());
    let mut files: Vec<_> = std::fs::read_dir(&dir).map(|d| d.flatten().map(|e| e.path()).collect()).unwrap_or_default();
    files.retain(|p| p.extension().is_some_and(|e| e == "m4a" || e == "mp4"));
    files.sort();
    let mut failed = Vec::new();
    for p in files {
        let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let out = std::process::Command::new(&exe)
            .args(["-hide_banner", "-nostdin", "-v", "error", "-cpuflags", "0", "-ignore_editlist", "1", "-flags2", "skip_manual", "-i"])
            .arg(&p)
            .args(["-map", "0:a:0", "-f", "f32le", "-"])
            .output()
            .expect("run ffmpeg");
        let reference = f32s(&out.stdout);
        let errors = String::from_utf8_lossy(&out.stderr).lines().filter(|l| l.contains("[aac")).count();
        let line = match decode_file(&p) {
            Ok((raw, _, rate, ch)) => {
                let d = Diff::new(&raw, &reference);
                let c = ch.max(1) as usize;
                let ltp = AacDecoder::new(&asc_of(&p)).is_ok_and(|d| d.oc[1].m4ac.object_type == super::AOT_AAC_LTP);
                if !d.equal() && !ltp {
                    failed.push(name.clone());
                }
                format!("{}{name}: {rate} Hz {ch} ch, {} samples: raw {} (ref {}{}); ffmpeg logged {errors} decoder errors", if ltp { "(LTP, not asserted) " } else { "" }, raw.len() / c, d.describe(c), reference.len() / c, if d.same_len { "" } else { ", length differs" })
            }
            Err(e) => {
                if !reference.is_empty() {
                    failed.push(name.clone());
                }
                format!("{name}: decoder error {e} (ref {} values)", reference.len())
            }
        };
        eprintln!("960 {line}");
    }
    assert!(failed.is_empty(), "not bit-exact with ffmpeg -cpuflags 0: {failed:?}");
}

/// SBR and PS signalled only in the stream (implicit signalling): the FATE SBR / PS samples
/// remuxed by the reference ffmpeg to ADTS (whose header has only the AAC-LC core and its
/// rate) and from there to MP4 (an AudioSpecificConfig of plain AAC-LC at the core rate).
/// FFmpeg then finds SBR (and PS for mono) in the first frame, doubles the rate and makes
/// mono stereo; the decoder must do the same, bit for bit, and report the format FFmpeg
/// reports: the core's before the first frame, the final one after it, as `probe` does.
/// (Implicit signalling cannot say SBR is downsampled: fsaac48 then decodes at 96 kHz, in
/// FFmpeg too.)
#[test]
fn implicit_sbr_matches_reference_ffmpeg() {
    let Some(dir) = std::env::var_os("CAPTARE_FATE_AAC") else { return };
    let Some(ff) = reftool::ffmpeg() else { return };
    let mut failed = Vec::new();
    for name in FATE_SBR {
        let src = Path::new(&dir).join(format!("{name}.mp4"));
        if !src.exists() {
            eprintln!("{name}: not in CAPTARE_FATE_AAC, skipped");
            continue;
        }
        let src = src.to_string_lossy().into_owned();
        let adts = ff.path(&format!("{name}_implicit.aac"));
        let mp4 = ff.path(&format!("{name}_implicit.m4a"));
        ff.run(&["-v", "error", "-i", &src, "-map", "0:a:0", "-c", "copy", "-f", "adts", &adts]);
        ff.run(&["-v", "error", "-i", &adts, "-c", "copy", &mp4]);
        for path in [&adts, &mp4] {
            let (line, exact) = compare(&ff, path);
            eprintln!("implicit {line}");
            if !exact {
                failed.push(line);
            }
        }
        // the format: before the first frame the core's, then the explicit file's
        let asc = asc_of(Path::new(&mp4));
        let lc = AacDecoder::new(&asc).map(|d| (d.sample_rate(), d.channels()));
        let mut demux = Demuxer::open_known(Path::new(&mp4)).unwrap();
        let first = std::iter::from_fn(|| demux.next().ok().flatten()).next().map(|(p, _)| p.data).unwrap_or_default();
        let probed = AacDecoder::probe(Some(&asc), 0, 0, &first).ok();
        let (_, _, rate, ch) = decode_file(Path::new(&mp4)).unwrap_or_default();
        let ffmpeg = ffmpeg_format(&ff, &mp4);
        eprintln!("implicit {name}: format before the first frame {lc:?}, probed {probed:?}, after decoding {:?}, ffmpeg {ffmpeg:?}", (rate, ch));
        if probed != ffmpeg || Some((rate, ch)) != ffmpeg || lc.as_ref().ok() == ffmpeg.as_ref() {
            failed.push(format!("{name}: probed {probed:?}, after decoding {:?}, ffmpeg {ffmpeg:?}, before the first frame {lc:?}", (rate, ch)));
        }
    }
    assert!(failed.is_empty(), "implicit SBR / PS:\n{}", failed.join("\n"));
}

/// The (sample rate, channels) ffmpeg decodes a file's first audio track to, from its log.
fn ffmpeg_format(ff: &RefFfmpeg, path: &str) -> Option<(u32, u16)> {
    let log = ff.run_log(&["-i", path, "-map", "0:a:0", "-t", "0.1", "-f", "f32le", &ff.path("format.raw")]);
    let line = log.lines().rev().find(|l| l.contains("Audio: pcm_f32le"))?;
    let mut parts = line.split(", ").skip(1);
    let rate = parts.next()?.strip_suffix(" Hz")?.parse().ok()?;
    let ch = match parts.next()? {
        "mono" => 1,
        "stereo" => 2,
        "5.1" | "5.1(side)" => 6,
        // "6 channels (FL+FR+...)" for a layout without a name
        other => other.split(" channels").next()?.parse().ok()?,
    };
    Some((rate, ch))
}

#[test]
fn sbr_ps_vlcs_complete() {
    // every bit pattern decodes: the codes of the SBR and PS codebooks are complete
    assert!(sbr::vlc_lengths_complete());
    assert!(ps::vlc_lengths_complete());
}

/// The AudioSpecificConfig of a file's audio track.
fn asc_of(path: &Path) -> Vec<u8> {
    Demuxer::open_known(path).ok().and_then(|d| d.tracks().iter().find(|t| t.is_audio()).map(|t| t.extradata.clone())).unwrap_or_default()
}

#[test]
fn table_invariants() {
    let t = tables();
    assert_eq!(TNS_MAX_BANDS_1024[3], 40);
    assert_eq!(TNS_MAX_BANDS_128[3], 14);
    // prediction only touches predictors that exist
    for (i, &m) in PRED_SFB_MAX.iter().enumerate() {
        assert!(SWB_OFFSET_1024[i][m as usize] as usize <= MAX_PREDICTORS);
    }
    // 2^0 and 2^1
    assert_eq!(t.pow2sf[200], 1.0);
    assert_eq!(t.pow2sf[204], 2.0);
    // n^(4/3)
    assert_eq!(f32::from_bits(t.cbrt[8]), 16.0);
    assert_eq!(f32::from_bits(t.cbrt[1]), 1.0);
    assert_eq!(t.kbd_long_1024.len(), 1024);
}

/// A stream to decode: (AudioSpecificConfig, packets, source samples if known).
type Stream = (Vec<u8>, Vec<Vec<u8>>, Vec<f32>);

/// Packets of the crate's own encoder: (AudioSpecificConfig, packets, source).
fn own_stream(rate: u32, ch: u16, secs: f32) -> Stream {
    let n = (rate as f32 * secs) as usize;
    let mut seed = 1u32;
    let src: Vec<f32> = (0..n * ch as usize)
        .map(|i| {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            let t = (i / ch as usize) as f32 / rate as f32;
            0.3 * (t * 440.0 * std::f32::consts::TAU).sin() + 0.05 * (seed as i32 as f32 / i32::MAX as f32)
        })
        .collect();
    let mut enc = AacEncoder::new(rate, ch, 64000 * ch as u32).unwrap();
    let mut pkts = Vec::new();
    for c in src.chunks(4096 * ch as usize) {
        pkts.extend(enc.encode(c).unwrap());
    }
    pkts.extend(enc.flush().unwrap());
    (enc.extradata().to_vec(), pkts.into_iter().map(|p| p.data).collect(), src)
}

#[test]
fn decodes_own_encoder() {
    for (rate, ch) in [(44100, 2u16), (16000, 1), (48000, 6)] {
        let (asc, pkts, src) = own_stream(rate, ch, 0.5);
        let mut dec = AacDecoder::new(&asc).unwrap();
        assert_eq!((dec.sample_rate(), dec.channels()), (rate, ch));
        let mut out = Vec::new();
        for p in &pkts {
            out.extend(dec.decode(p).unwrap());
        }
        assert_eq!(out.len(), pkts.len() * 1024 * ch as usize);
        // the encoder's 1024 samples of delay: the first channel tracks the source
        let c = ch as usize;
        let (mut sig, mut err) = (0.0f64, 0.0f64);
        for i in 2048..src.len() / c - 2048 {
            let (a, b) = (src[i * c] as f64, out[(i + 1024) * c] as f64);
            sig += a * a;
            err += (a - b) * (a - b);
        }
        let snr = 10.0 * (sig / err.max(1e-30)).log10();
        assert!(snr > 10.0, "{rate} Hz {ch} ch: SNR {snr:.1} dB");
    }
}

/// Random bytes (xorshift).
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
}

/// The FATE SBR / PS samples (when `CAPTARE_FATE_AAC` has them) as (AudioSpecificConfig,
/// the first packets), each twice: as signalled, and with a plain AAC-LC config at the core
/// rate (SBR / PS then found in the stream).
fn sbr_streams() -> Vec<Stream> {
    let Some(dir) = std::env::var_os("CAPTARE_FATE_AAC") else { return Vec::new() };
    let mut out = Vec::new();
    for name in FATE_SBR {
        let Ok(mut demux) = Demuxer::open_known(&Path::new(&dir).join(format!("{name}.mp4"))) else { continue };
        let Some(asc) = demux.tracks().iter().find(|t| t.is_audio()).map(|t| t.extradata.clone()) else { continue };
        let pkts: Vec<Vec<u8>> = std::iter::from_fn(|| demux.next().ok().flatten()).take(60).map(|(p, _)| p.data).collect();
        if let Ok(c) = crate::audio::asc::parse(&asc, true)
            && c.chan_config != 0
        {
            // object type 2, the core's rate index and channel configuration, 1024 samples
            let lc = (2u16 << 11) | ((c.sampling_index as u16) << 7) | ((c.chan_config as u16) << 3) | ((c.frame_length == 960) as u16) << 2;
            out.push((lc.to_be_bytes().to_vec(), pkts.clone(), Vec::new()));
        }
        out.push((asc, pkts, Vec::new()));
    }
    out
}

/// Feeds corrupted streams; returns the slowest packet.
fn fuzz(iterations: usize, seed: u64) -> Duration {
    let mut rng = Rng(seed);
    let mut slowest = Duration::ZERO;
    let mut streams = vec![own_stream(44100, 2, 0.3), own_stream(22050, 1, 0.3), own_stream(48000, 6, 0.2)];
    streams.extend(sbr_streams());
    let mut time = |dec: &mut AacDecoder, p: &[u8]| {
        let t = Instant::now();
        let _ = dec.decode(p);
        slowest = slowest.max(t.elapsed());
    };
    for it in 0..iterations {
        let (asc, pkts, _) = &streams[it % streams.len()];
        let mut asc = asc.clone();
        if it % 7 == 3 {
            // absurd configurations
            let i = rng.next() as usize % asc.len();
            asc[i] ^= 1 << (rng.next() % 8);
            if rng.next().is_multiple_of(3) {
                asc.extend((0..rng.next() % 12).map(|_| rng.next() as u8));
            }
        }
        let dec = if it % 5 == 4 { AacDecoder::from_params(rng.next() as u32 % 100000, rng.next() as u16 % 30) } else { AacDecoder::new(&asc) };
        let Ok(mut dec) = dec else { continue };
        for p in pkts {
            let mut p = p.clone();
            match rng.next() % 8 {
                0 => p.truncate(rng.next() as usize % (p.len() + 1)),
                1 | 2 => {
                    for _ in 0..1 + rng.next() % 6 {
                        let i = rng.next() as usize % p.len().max(1);
                        if let Some(b) = p.get_mut(i) {
                            *b ^= 1 << (rng.next() % 8);
                        }
                    }
                }
                3 => p = (0..rng.next() % 400).map(|_| rng.next() as u8).collect(),
                4 => p.clear(),
                5 => {
                    // an ADTS header in front, valid or not
                    let mut h = vec![0xFF, 0xF1, rng.next() as u8, rng.next() as u8, rng.next() as u8, rng.next() as u8, rng.next() as u8];
                    h.extend_from_slice(&p);
                    p = h;
                }
                _ => {}
            }
            time(&mut dec, &p);
        }
        dec.flush();
    }
    slowest
}

#[test]
fn corrupt_input_never_panics() {
    fuzz(60, 0x9E3779B97F4A7C15);
}

#[test]
#[ignore = "long fuzz run"]
fn corrupt_input_never_panics_long() {
    let slowest = fuzz(20000, 0xD1B54A32D192ED03);
    eprintln!("slowest packet {slowest:?}");
    assert!(slowest < Duration::from_millis(200), "a packet took {slowest:?}");
}
