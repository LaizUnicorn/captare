//! Acceptance tests for the AAC encoder port: the same samples go through FFmpeg's encoder and
//! this one, both outputs are decoded by FFmpeg and compared against the source.
//!
//! The reference FFmpeg comes from the CAPTARE_REF_FFMPEG environment variable, else `ffmpeg`
//! on PATH; without one the comparison tests print why and pass.
//! Rust port of FFmpeg (LGPL-2.1-or-later), see NOTICE.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Instant;

use super::AacEncoder;

fn ref_ffmpeg() -> Option<PathBuf> {
    let cand = std::env::var_os("CAPTARE_REF_FFMPEG").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("ffmpeg"));
    match Command::new(&cand).arg("-version").output() {
        Ok(o) if o.status.success() => Some(cand),
        _ => {
            eprintln!("aac tests: no reference FFmpeg (set CAPTARE_REF_FFMPEG or put ffmpeg on PATH); skipping");
            None
        }
    }
}

fn run(ff: &Path, args: &[&str]) -> (bool, String) {
    let o = Command::new(ff).args(["-hide_banner", "-nostdin", "-y"]).args(args).output().expect("run ffmpeg");
    (o.status.success(), String::from_utf8_lossy(&o.stderr).into_owned())
}

fn read_f32(p: &Path) -> Vec<f32> {
    let b = std::fs::read(p).unwrap();
    b.as_chunks::<4>().0.iter().map(|c| f32::from_le_bytes(*c)).collect()
}

fn write_f32(p: &Path, v: &[f32]) {
    let mut b = Vec::with_capacity(v.len() * 4);
    for x in v {
        b.extend_from_slice(&x.to_le_bytes());
    }
    std::fs::write(p, b).unwrap();
}

/// ADTS header (no CRC) in front of a raw AAC-LC frame.
fn adts_frame(out: &mut Vec<u8>, sri: u8, chcfg: u8, data: &[u8]) {
    let len = data.len() + 7;
    out.push(0xFF);
    out.push(0xF1);
    out.push((1 << 6) | (sri << 2) | (chcfg >> 2));
    out.push(((chcfg & 3) << 6) | ((len >> 11) as u8 & 3));
    out.push((len >> 3) as u8);
    out.push((((len & 7) as u8) << 5) | 0x1F);
    out.push(0xFC);
    out.extend_from_slice(data);
}

fn adts_payloads(b: &[u8]) -> Vec<&[u8]> {
    let mut i = 0;
    let mut v = Vec::new();
    while i + 7 <= b.len() {
        assert!(b[i] == 0xFF && b[i + 1] & 0xF0 == 0xF0, "bad ADTS sync");
        let len = ((b[i + 3] as usize & 3) << 11) | ((b[i + 4] as usize) << 3) | (b[i + 5] as usize >> 5);
        v.push(&b[i + 7..i + len]);
        i += len;
    }
    v
}

/// The AudioSpecificConfig FFmpeg stores in an MP4's esds box.
fn mp4_asc(b: &[u8]) -> Vec<u8> {
    let p = b.windows(4).position(|w| w == b"esds").expect("esds");
    let mut i = p + 8;
    while i < b.len() {
        let tag = b[i];
        i += 1;
        let mut len = 0usize;
        loop {
            let c = b[i];
            i += 1;
            len = (len << 7) | (c as usize & 0x7F);
            if c & 0x80 == 0 {
                break;
            }
        }
        match tag {
            0x03 => i += 3,
            0x04 => i += 13,
            0x05 => return b[i..i + len].to_vec(),
            _ => i += len,
        }
    }
    panic!("no DecoderSpecificInfo")
}

fn snr_db(src: &[f32], dec: &[f32], off: usize) -> f64 {
    let mut s = 0.0f64;
    let mut n = 0.0f64;
    for (i, &x) in src.iter().enumerate() {
        let d = dec.get(off + i).copied().unwrap_or(0.0);
        s += x as f64 * x as f64;
        n += (x as f64 - d as f64) * (x as f64 - d as f64);
    }
    10.0 * (s / n.max(1e-30)).log10()
}

/// Segmental SNR over 1024-sample-per-channel blocks (clamped to [-10, 60] dB).
fn seg_snr_db(src: &[f32], dec: &[f32], off: usize, ch: usize) -> f64 {
    let blk = 1024 * ch;
    let mut tot = 0.0;
    let mut cnt = 0;
    for b in (0..src.len()).step_by(blk) {
        let e = (b + blk).min(src.len());
        let mut s = 0.0f64;
        let mut n = 0.0f64;
        for i in b..e {
            let x = src[i] as f64;
            let d = dec.get(off + i).copied().unwrap_or(0.0) as f64;
            s += x * x;
            n += (x - d) * (x - d);
        }
        if s < 1e-9 {
            continue;
        }
        tot += (10.0 * (s / n.max(1e-30)).log10()).clamp(-10.0, 60.0);
        cnt += 1;
    }
    tot / cnt.max(1) as f64
}

fn encode_mine(raw: &[f32], rate: u32, ch: u16, br: u32) -> (Vec<u8>, usize, Vec<u8>, i64, f64) {
    let mut enc = AacEncoder::new(rate, ch, br).unwrap();
    let sri = super::MPEG4_SAMPLE_RATES.iter().position(|&r| r == rate).unwrap() as u8;
    let chcfg = match ch {
        8 => 7,
        c => c as u8,
    };
    let t0 = Instant::now();
    let mut pkts = Vec::new();
    for chunk in raw.chunks(4096 * ch as usize) {
        pkts.extend(enc.encode(chunk).unwrap());
    }
    pkts.extend(enc.flush().unwrap());
    let secs = t0.elapsed().as_secs_f64();
    let mut out = Vec::new();
    let mut dur = 0;
    for (i, p) in pkts.iter().enumerate() {
        assert_eq!(p.pts, -1024 + 1024 * i as i64);
        dur += p.duration;
        adts_frame(&mut out, sri, chcfg, &p.data);
    }
    (out, pkts.len(), enc.extradata().to_vec(), dur, secs)
}

struct Case {
    name: &'static str,
    src: &'static str,
    rate: u32,
    ch: u16,
}

fn compare(ff: &Path, dir: &Path, c: &Case) -> String {
    let rs = c.rate.to_string();
    let cs = c.ch.to_string();
    let raw = dir.join(format!("{}.raw", c.name));
    let rawp = raw.to_str().unwrap();
    let (ok, err) = run(ff, &["-v", "error", "-f", "lavfi", "-i", c.src, "-ac", &cs, "-ar", &rs, "-f", "f32le", rawp]);
    assert!(ok, "{}: lavfi failed: {err}", c.name);
    let src = read_f32(&raw);
    let n = src.len() / c.ch as usize;

    let refa = dir.join(format!("{}_ref.aac", c.name));
    let t0 = Instant::now();
    let (ok, err) = run(
        ff,
        &["-v", "error", "-f", "f32le", "-ar", &rs, "-ac", &cs, "-i", rawp, "-c:a", "aac", "-b:a", "160k", "-f", "adts", refa.to_str().unwrap()],
    );
    let ref_secs = t0.elapsed().as_secs_f64();
    assert!(ok, "{}: reference encode failed: {err}", c.name);
    let refm = dir.join(format!("{}_ref.mp4", c.name));
    let (ok, err) = run(
        ff,
        &["-v", "error", "-f", "f32le", "-ar", &rs, "-ac", &cs, "-i", rawp, "-c:a", "aac", "-b:a", "160k", "-t", "0.1", refm.to_str().unwrap()],
    );
    assert!(ok, "{}: reference mp4 failed: {err}", c.name);
    let ref_asc = mp4_asc(&std::fs::read(&refm).unwrap());

    let (mine_bytes, mine_pkts, mine_asc, dur, my_secs) = encode_mine(&src, c.rate, c.ch, 160_000);
    let mine = dir.join(format!("{}_mine.aac", c.name));
    std::fs::write(&mine, &mine_bytes).unwrap();
    assert_eq!(dur, n as i64 + 1024, "{}: durations must cover the input plus the delay", c.name);

    // decode both; the decoder output starts with the 1024-sample priming
    let mut res = Vec::new();
    for f in [&refa, &mine] {
        let out = f.with_extension("dec");
        let (ok, err) = run(ff, &["-v", "error", "-i", f.to_str().unwrap(), "-f", "f32le", out.to_str().unwrap()]);
        assert!(ok, "{}: decode failed: {err}", c.name);
        assert!(err.trim().is_empty(), "{}: decoder complained about {}: {err}", c.name, f.display());
        let dec = read_f32(&out);
        let off = 1024 * c.ch as usize;
        res.push((snr_db(&src, &dec, off), seg_snr_db(&src, &dec, off, c.ch as usize)));
    }
    let ref_bytes = std::fs::read(&refa).unwrap();
    let ref_frames = adts_payloads(&ref_bytes);
    let ref_pkts = ref_frames.len();
    let same = adts_payloads(&mine_bytes).iter().zip(&ref_frames).filter(|(a, b)| a == b).count();
    let (ok, err) = run(ff, &["-v", "error", "-i", mine.to_str().unwrap(), "-f", "null", "-"]);
    assert!(ok && err.trim().is_empty(), "{}: decoding mine is not silent: {err}", c.name);

    let size_diff = (mine_bytes.len() as f64 - ref_bytes.len() as f64) / ref_bytes.len() as f64 * 100.0;
    let line = format!(
        "{:<14} ref: {:>7} B {:>4} pk SNR {:6.2} dB seg {:6.2} dB | mine: {:>7} B {:>4} pk SNR {:6.2} dB seg {:6.2} dB | size {:+5.2}% dSNR {:+5.2} dB dSeg {:+5.2} dB | asc {} | {} identical | time ref {:.2}s mine {:.2}s",
        c.name,
        ref_bytes.len(),
        ref_pkts,
        res[0].0,
        res[0].1,
        mine_bytes.len(),
        mine_pkts,
        res[1].0,
        res[1].1,
        size_diff,
        res[1].0 - res[0].0,
        res[1].1 - res[0].1,
        if ref_asc == mine_asc { "same" } else { "DIFFERENT" },
        same,
        ref_secs,
        my_secs
    );
    eprintln!("{line}");
    assert_eq!(mine_pkts, ref_pkts, "{}: packet count", c.name);
    assert_eq!(mine_asc, ref_asc, "{}: AudioSpecificConfig", c.name);
    line
}

const CASES: &[Case] = &[
    Case { name: "sine1k_st48", src: "sine=frequency=1000:sample_rate=48000:duration=5", rate: 48000, ch: 2 },
    Case { name: "noise_st48", src: "anoisesrc=d=5:r=48000:a=0.3:seed=7", rate: 48000, ch: 2 },
    Case {
        name: "clicks_st48",
        src: "aevalsrc=exprs='0.05*sin(2*PI*440*t)+if(lt(mod(t,0.37),0.004),0.8*sin(2*PI*2500*t),0)':s=48000:d=5",
        rate: 48000,
        ch: 2,
    },
    Case {
        name: "phase_st48",
        src: "aevalsrc=exprs='0.4*sin(2*PI*600*t)+0.1*sin(2*PI*5300*t)|0.4*sin(2*PI*600*t+1.2)+0.1*sin(2*PI*5300*t+2.0)':s=48000:d=5",
        rate: 48000,
        ch: 2,
    },
    Case {
        name: "mix_st44",
        src: "aevalsrc=exprs='0.2*sin(2*PI*220*t)+0.1*sin(2*PI*1760*t)+0.05*sin(2*PI*7040*t)+0.04*(random(0)*2-1)|0.2*sin(2*PI*330*t)+0.08*sin(2*PI*2640*t)+0.04*(random(1)*2-1)':s=44100:d=5",
        rate: 44100,
        ch: 2,
    },
    Case {
        name: "sweep_mono48",
        src: "aevalsrc=exprs='0.5*sin(2*PI*(200+1500*t)*t)':s=48000:d=5",
        rate: 48000,
        ch: 1,
    },
    Case {
        name: "tones_5.1_48",
        src: "aevalsrc=exprs='0.3*sin(2*PI*300*t)|0.3*sin(2*PI*500*t)|0.3*sin(2*PI*700*t)+0.02*(random(0)*2-1)|0.2*sin(2*PI*60*t)|0.2*sin(2*PI*1100*t)|0.2*sin(2*PI*1300*t)+0.03*(random(1)*2-1)':s=48000:d=5:c=5.1",
        rate: 48000,
        ch: 6,
    },
];

#[test]
fn matches_reference_ffmpeg() {
    let Some(ff) = ref_ffmpeg() else { return };
    if cfg!(debug_assertions) && std::env::var_os("CAPTARE_AAC_FULL").is_none() {
        // the debug build is slow: run the first two cases; release runs all
        eprintln!("aac tests: debug build, running a subset (release or CAPTARE_AAC_FULL=1 runs all)");
    }
    let dir = tempfile::tempdir().unwrap();
    let all = !cfg!(debug_assertions) || std::env::var_os("CAPTARE_AAC_FULL").is_some();
    let mut lines = Vec::new();
    for c in CASES.iter().take(if all { CASES.len() } else { 2 }) {
        lines.push(compare(&ff, dir.path(), c));
    }
    for l in &lines {
        eprintln!("{l}");
    }
}

#[test]
fn speed_60s_stereo() {
    let Some(ff) = ref_ffmpeg() else { return };
    if cfg!(debug_assertions) {
        eprintln!("aac speed test: debug build, skipped (run with --release)");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let raw = dir.path().join("m60.raw");
    let src = "aevalsrc=exprs='0.2*sin(2*PI*220*t)+0.1*sin(2*PI*1760*t*(1+0.1*sin(t)))+0.05*(random(0)*2-1)|0.2*sin(2*PI*330*t)+0.08*sin(2*PI*2640*t)+0.05*(random(1)*2-1)':s=48000:d=60";
    let (ok, err) = run(&ff, &["-v", "error", "-f", "lavfi", "-i", src, "-f", "f32le", raw.to_str().unwrap()]);
    assert!(ok, "{err}");
    let samples = read_f32(&raw);
    let t0 = Instant::now();
    let (ok, err) = run(
        &ff,
        &[
            "-v", "error", "-f", "f32le", "-ar", "48000", "-ac", "2", "-i", raw.to_str().unwrap(), "-c:a", "aac", "-b:a", "160k", "-f",
            "adts", dir.path().join("r.aac").to_str().unwrap(),
        ],
    );
    let ref_secs = t0.elapsed().as_secs_f64();
    assert!(ok, "{err}");
    let (bytes, _, _, _, my_secs) = encode_mine(&samples, 48000, 2, 160_000);
    let ref_len = std::fs::metadata(dir.path().join("r.aac")).unwrap().len();
    eprintln!(
        "aac speed: 60 s 48 kHz stereo: mine {:.2} s ({:.0}x real time, {} B), reference ffmpeg {:.2} s ({:.0}x, {} B, incl. process start)",
        my_secs,
        60.0 / my_secs,
        bytes.len(),
        ref_secs,
        60.0 / ref_secs,
        ref_len
    );
    assert!(my_secs < 20.0, "slower than 3x real time");
}

#[test]
fn packet_timing_without_ffmpeg() {
    // 2.5 frames of input -> ceil((2560 + 1024) / 1024) = 4 packets, last one short
    let mut enc = AacEncoder::new(48000, 2, 160_000).unwrap();
    let input: Vec<f32> = (0..2560 * 2).map(|i| ((i / 2) as f32 * 0.05).sin() * 0.3).collect();
    let mut p = enc.encode(&input).unwrap();
    p.extend(enc.flush().unwrap());
    assert_eq!(p.len(), 4);
    assert_eq!(p.iter().map(|x| x.pts).collect::<Vec<_>>(), vec![-1024, 0, 1024, 2048]);
    assert_eq!(p.iter().map(|x| x.duration).collect::<Vec<_>>(), vec![1024, 1024, 1024, 512]);
    assert_eq!(enc.extradata(), &[0x11, 0x90, 0x56, 0xE5, 0x00]);
    assert_eq!(enc.initial_padding(), 1024);
    let _ = write_f32;
}

#[test]
fn every_rate_and_layout_encodes() {
    let ff = std::env::var_os("CAPTARE_REF_FFMPEG").map(PathBuf::from).filter(|p| p.exists());
    let dir = tempfile::tempdir().unwrap();
    for &rate in &super::MPEG4_SAMPLE_RATES {
        for ch in 1..=8u16 {
            let n = rate as usize / 2;
            let input: Vec<f32> = (0..n * ch as usize)
                .map(|i| {
                    let (t, c) = ((i / ch as usize) as f32 / rate as f32, (i % ch as usize) as f32);
                    0.3 * (2.0 * std::f32::consts::PI * (300.0 + 150.0 * c) * t).sin()
                        + if (i / ch as usize) % 4000 < 40 { 0.4 } else { 0.0 }
                })
                .collect();
            let (bytes, pkts, _, dur, _) = encode_mine(&input, rate, ch, 160_000);
            assert_eq!(pkts, (n + 1024).div_ceil(1024), "{rate} Hz {ch} ch");
            assert_eq!(dur, n as i64 + 1024);
            // channel configurations 1-6 and 8 (7.1) fit ADTS without a PCE
            if let Some(ff) = ff.as_deref().filter(|_| ch != 3 && ch != 7) {
                let f = dir.path().join(format!("r{rate}c{ch}.aac"));
                std::fs::write(&f, &bytes).unwrap();
                let (ok, err) = run(ff, &["-v", "error", "-i", f.to_str().unwrap(), "-f", "null", "-"]);
                assert!(ok && err.trim().is_empty(), "{rate} Hz {ch} ch: {err}");
            }
        }
    }
}

/// Every layout FFmpeg's encoder takes (up to 8 channels): the AudioSpecificConfig (channel
/// configuration or PCE, with the height extension for top channels) is FFmpeg's, the layout
/// FFmpeg's own decoder reads back from it is the input's, and the sound comes back. The
/// count's default layout codes as `AacEncoder::new` does.
#[test]
fn layouts_like_ffmpeg() {
    use crate::audio::aac::dec::AacDecoder;
    use crate::audio::resample::ch;
    for n in 1..=8 {
        let a = AacEncoder::new(48000, n, 0).unwrap();
        let b = AacEncoder::with_layout(48000, n, ch::default_layout(n as usize), 0).unwrap();
        assert_eq!(a.extradata(), b.extradata(), "{n} channels: default layout");
    }
    assert!(AacEncoder::with_layout(48000, 6, 0x0cf, 0).is_err(), "FL+FR+FC+LFE+FLC+FRC is refused");
    let Some(ff) = ref_ffmpeg() else { return };
    let dir = tempfile::tempdir().unwrap();
    let masks: Vec<u64> = super::NORMAL_CONFIGS.iter().map(|c| c.1).chain(super::PCE_CONFIGS.iter().map(|p| p.mask)).collect();
    for (k, mask) in masks.into_iter().enumerate() {
        let n = mask.count_ones() as usize;
        let desc = ch::describe(mask);
        // a distinct tone per channel; low ones for the LFE channels (coded up to ~120 Hz)
        let bits: Vec<u64> = (0..64).map(|b| 1u64 << b).filter(|b| mask & b != 0).collect();
        let exprs = bits.iter().enumerate().map(|(c, &b)| if b == ch::LOW_FREQUENCY || b == ch::LOW_FREQUENCY_2 { format!("0.3*sin(2*PI*{}*t)", 40 + 25 * c) } else { format!("0.3*sin(2*PI*{}*t)", 300 + 170 * c) }).collect::<Vec<_>>().join("|");
        let raw = dir.path().join(format!("l{k}.raw"));
        let (ok, err) = run(&ff, &["-v", "error", "-f", "lavfi", "-i", &format!("aevalsrc=exprs='{exprs}':s=48000:d=0.5"), "-f", "f32le", raw.to_str().unwrap()]);
        assert!(ok, "{desc}: {err}");
        let refm = dir.path().join(format!("l{k}.mp4"));
        let (ok, err) = run(&ff, &["-v", "error", "-f", "f32le", "-ar", "48000", "-ch_layout", &desc, "-i", raw.to_str().unwrap(), "-c:a", "aac", "-flags:a", "+bitexact", "-b:a", "160k", refm.to_str().unwrap()]);
        assert!(ok, "{desc}: reference encode failed: {err}");
        let ref_asc = mp4_asc(&std::fs::read(&refm).unwrap());
        let src = read_f32(&raw);
        let mut enc = AacEncoder::with_layout(48000, n as u16, mask, 160_000).unwrap();
        assert_eq!(enc.extradata(), &ref_asc[..], "{desc}: AudioSpecificConfig");
        let mut pkts = enc.encode(&src).unwrap();
        pkts.extend(enc.flush().unwrap());
        let mut dec = AacDecoder::new(enc.extradata()).unwrap();
        let mut out = Vec::new();
        for p in &pkts {
            out.extend(dec.decode(&p.data).unwrap());
        }
        // a PCE names element positions, not every channel: FFmpeg codes 2_2 (FL+FR+SL+SR)
        // as quad's back pair, so any decoder (FFmpeg's too: its ASC, a bit-exact decoder)
        // reads it back as quad
        let back = dec.channel_mask();
        if back != mask {
            eprintln!("{desc:<40} reads back as {}", ch::describe(back));
            assert_eq!(back.count_ones(), mask.count_ones(), "{desc}: read back as {}", ch::describe(back));
        }
        let snr = snr_db(&src, &out, 1024 * n);
        // FFmpeg's own encode of the same input, decoded by FFmpeg (priming trimmed)
        let refd = dir.path().join(format!("l{k}.dec"));
        let (ok, err) = run(&ff, &["-v", "error", "-i", refm.to_str().unwrap(), "-f", "f32le", refd.to_str().unwrap()]);
        assert!(ok, "{desc}: {err}");
        let ref_snr = snr_db(&src, &read_f32(&refd), 0);
        if back == mask {
            // read back as written: in place, so as close to the input as FFmpeg's encode
            assert!(snr >= ref_snr - 1.5, "{desc}: SNR {snr:.1} vs ffmpeg's {ref_snr:.1}");
        }
        eprintln!("{desc:<40} chcfg {:>2} asc {} bytes | SNR mine {snr:.1} dB, ffmpeg's {ref_snr:.1} dB", enc.extradata()[1] >> 3 & 15, ref_asc.len());
        // the channels come out where FFmpeg's encode puts them: each of ours decoded is
        // nearest the same channel of FFmpeg's encode decoded (a distinct tone in each; for
        // the layouts read back as another, both are reordered alike)
        let theirs = read_f32(&refd);
        let frames = (theirs.len() / n).min(out.len() / n - 1024);
        for c in 0..n {
            let err = |sc: usize| (2048..frames).map(|i| (out[(i + 1024) * n + c] - theirs[i * n + sc]).powi(2) as f64).sum::<f64>();
            let best = (0..n).min_by(|&x, &y| err(x).total_cmp(&err(y))).unwrap();
            assert_eq!(best, c, "{desc}: our channel {c} is FFmpeg's channel {best}");
        }
    }
}
