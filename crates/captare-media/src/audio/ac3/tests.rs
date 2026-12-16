//! Against the reference ffmpeg (env `CAPTARE_REF_FFMPEG`), bit for bit with its plain C code
//! (`-cpuflags 0`): files its encoders make, and streams made here out of random bits that
//! obey the syntax. These use what FFmpeg's encoders never do: transforms of two lengths,
//! dither, delta bit allocation, dynamic range, phase flags, and in E-AC-3 the adaptive hybrid
//! transform with its gains and vectors, spectral extension with attenuation, short frames and
//! dependent substreams. And damage: never a panic, and FFmpeg's samples in place of what is
//! broken.

use super::*;
use crate::audio::resample::Resampler;
use crate::demux::es::Frames;
use crate::filter::reftool;

fn f32s(b: &[u8]) -> Vec<f32> {
    b.as_chunks::<4>().0.iter().map(|c| f32::from_le_bytes(*c)).collect()
}

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0.wrapping_mul(0x2545F4914F6CDD1D) >> 32) as u32
    }

    fn below(&mut self, n: usize) -> usize {
        self.next() as usize % n
    }
}

/// What a file decodes to: the samples, and the same mixed into two channels.
fn decode(path: &str) -> (Vec<f32>, Vec<f32>) {
    let mut frames = Frames::open(path.as_ref()).unwrap().unwrap_or_else(|| panic!("{path}: not read"));
    let mut d = Ac3Decoder::new();
    let (mut all, mut mixed) = (Vec::new(), Vec::new());
    #[allow(clippy::type_complexity)] // what it was made for, and it
    let mut mixer: Option<((u32, u64, Option<MixLevels>), Resampler)> = None;
    while let Some((frame, _)) = frames.next().unwrap() {
        let Ok(s) = d.decode(&frame) else { continue };
        if s.is_empty() {
            continue;
        }
        let now = (d.sample_rate(), d.channel_mask(), d.mix());
        if mixer.as_ref().is_none_or(|m| m.0 != now) {
            mixer = Some((now, Resampler::mixing((now.0, d.channels() as usize, now.1), (now.0, 2, ch::STEREO), now.2, false).unwrap()));
        }
        mixed.extend(mixer.as_mut().unwrap().1.process(&s));
        all.extend(s);
    }
    (all, mixed)
}

/// Where two outputs differ first, if they do.
fn difference(ours: &[f32], theirs: &[f32]) -> Option<String> {
    let at = ours.iter().zip(theirs).position(|(a, b)| a.to_bits() != (b + 0.0).to_bits());
    let worst = ours.iter().zip(theirs).map(|(a, b)| (a - b).abs()).fold(0.0, f32::max);
    (at.is_some() || ours.len() != theirs.len()).then(|| format!("{} samples for {}, first at {at:?}, worst {worst:e}", ours.len(), theirs.len()))
}

/// Compares a file with FFmpeg; what differs.
fn compare(path: &str, format: &str) -> Result<usize, String> {
    let (all, mixed) = decode(path);
    // (Not `run`: a file with nothing whole in it is an error.)
    let exe = std::env::var_os("CAPTARE_REF_FFMPEG").unwrap_or_else(|| "ffmpeg".into());
    let reference = |more: &[&str]| {
        let args = [&["-v", "quiet", "-nostdin", "-cpuflags", "0", "-f", format, "-i", path], more, &["-f", "f32le", "-"]].concat();
        f32s(&std::process::Command::new(&exe).args(args).output().expect("run ffmpeg").stdout)
    };
    if let Some(d) = difference(&all, &reference(&[])) {
        return Err(format!("{path}: {d}"));
    }
    if let Some(d) = difference(&mixed, &reference(&["-ac", "2"])) {
        return Err(format!("{path} mixed: {d}"));
    }
    Ok(all.len())
}

#[test]
fn encoded_like_ffmpeg() {
    let Some(ff) = reftool::ffmpeg() else { return };
    let mut cases = Vec::new();
    let layouts = ["mono", "stereo", "3.0(back)", "3.0", "quad(side)", "quad", "4.0", "5.0(side)", "5.0", "2.1", "3.1", "4.1", "5.1(side)", "5.1"];
    let rates = ["48000", "44100", "32000"];
    for codec in ["ac3", "eac3"] {
        for (i, l) in layouts.iter().enumerate() {
            for (j, r) in rates.iter().enumerate() {
                cases.push((codec, *l, *r, ["96k", "192k", "448k", "640k"][(i + j) % 4], &[][..]));
            }
        }
        for rate in ["64k", "128k", "256k", "384k", "640k"] {
            for l in ["mono", "stereo", "5.1(side)"] {
                // The least FFmpeg's encoder gets these sounds into.
                if l == "5.1(side)" && rate == "64k" {
                    continue;
                }
                cases.push((codec, l, "48000", rate, &[]));
            }
        }
        for more in [&["-channel_coupling", "0"][..], &["-cpl_start_band", "1"], &["-cpl_start_band", "12"], &["-stereo_rematrixing", "0"], &["-cutoff", "20000"], &["-dialnorm", "-12", "-dmix_mode", "ltrt"],
            &["-dmix_mode", "loro", "-loro_cmixlev", "0.5", "-loro_surmixlev", "0.5"], &["-center_mixlev", "0.5", "-surround_mixlev", "0.0"], &["-dmix_mode", "ltrt", "-ltrt_cmixlev", "1.414", "-ltrt_surmixlev", "0.841"]]
        {
            for l in ["stereo", "5.1(side)"] {
                cases.push((codec, l, "48000", "192k", more));
            }
        }
    }
    let mut failed = Vec::new();
    let mut samples = 0;
    for (i, (codec, layout, rate, bits, more)) in cases.iter().enumerate() {
        // Tones, noise and clicks, different in every channel.
        let sound: Vec<String> = (0..6).map(|c| format!("0.{}*sin({}*t*(1+t))+0.1*(random({c})-0.5)*gt(mod(t*{},1),0.6)+0.6*lt(mod(t,0.11{c}),0.0004)", c + 1, 1500 * (c + 1) * (c + 1), c + 3)).collect();
        let n = match *layout { "mono" => 1, "stereo" => 2, l if l.starts_with("3.0") || l == "2.1" => 3, l if l.starts_with("quad") || l == "4.0" || l == "3.1" => 4, l if l.starts_with("5.0") || l == "4.1" => 5, _ => 6 };
        let source = format!("aevalsrc='{}':s={rate}:d=0.7:c={layout}", sound[..n].join("|"));
        let f = ff.path(&format!("{i}_{codec}_{layout}_{rate}_{bits}.{codec}"));
        ff.run(&[&["-v", "error", "-f", "lavfi", "-i", &source, "-c:a", codec, "-b:a", bits], *more, &[&f]].concat());
        match compare(&f, codec) {
            Ok(n) => samples += n,
            Err(e) => failed.push(e),
        }
    }
    eprintln!("{} files, {samples} samples", cases.len());
    if let Some(keep) = std::env::var_os("CAPTARE_TEST_KEEP") {
        for f in std::fs::read_dir(ff.dir.path()).unwrap().flatten() {
            let _ = std::fs::copy(f.path(), std::path::Path::new(&keep).join(f.file_name()));
        }
    }
    assert!(failed.is_empty(), "{} of {} differ:\n{}", failed.len(), cases.len(), failed.join("\n"));
}

/// What the made streams hold.
#[derive(Default, Debug)]
struct Used {
    frames: usize,
    blocks: usize,
    different_lengths: usize,
    short: usize,
    no_dither: usize,
    coupling: usize,
    coupling_with_extension: usize,
    phase: usize,
    rematrix: usize,
    delta_allocation: usize,
    reused_exponents: usize,
    extension: usize,
    attenuation: usize,
    hybrid: usize,
    hybrid_coupling: usize,
    hybrid_lfe: usize,
    dependent: usize,
    few_blocks: usize,
}

/// A frame: its header in full, the rest at random, mended where the decoder stops until it
/// goes through.
struct Maker {
    rng: Rng,
    d: Ac3Decoder,
    used: Used,
}

type Saved = (State, Noise);

impl Maker {
    fn save(&self) -> Saved {
        (self.d.s.as_ref().clone(), self.d.noise.clone())
    }

    fn load(&mut self, s: &Saved) {
        (*self.d.s, self.d.noise) = s.clone();
    }

    /// Bits `from..to` at random.
    fn scramble(&mut self, frame: &mut [u8], from: usize, to: usize) {
        for i in from..to.min(frame.len() * 8) {
            frame[i / 8] = frame[i / 8] & !(0x80 >> (i % 8)) | if self.rng.next() & 1 == 1 { 0x80 >> (i % 8) } else { 0 };
        }
    }

    /// `head` is the fixed start: (value, bits). The state goes on after the frame.
    fn frame(&mut self, head: &[(u32, u32)], size: usize) -> Vec<u8> {
        let before = self.save();
        for again in 0.. {
            if again == 2000 {
                panic!("no frame of {size} bytes for {head:?}");
            }
            self.load(&before);
            let mut frame = vec![0u8; size];
            self.scramble(&mut frame, 0, size * 8);
            let mut at = 0;
            for &(v, n) in head {
                for k in (0..n).rev() {
                    frame[at / 8] = frame[at / 8] & !(0x80 >> (at % 8)) | if v >> k & 1 == 1 { 0x80 >> (at % 8) } else { 0 };
                    at += 1;
                }
            }
            if self.fill(&mut frame, at) {
                return frame;
            }
        }
        unreachable!()
    }

    fn fill(&mut self, frame: &mut [u8], fixed: usize) -> bool {
        let before = self.save();
        // E-AC-3's rarer tools get a share of the frames.
        let hybrid = self.rng.below(3) > 0;
        let mut tries = 0;
        let mut at = loop {
            self.load(&before);
            let mut b = Bits::new(frame);
            let good = self.d.header(&mut b).is_ok();
            let s = &self.d.s;
            if good && (!hybrid || tries > 400 || !s.eac3 || s.num_blocks < 6 || s.uses_aht.contains(&true)) && b.count() < frame.len() * 2 {
                break b.count();
            }
            tries += 1;
            if tries > 4000 {
                return false;
            }
            self.scramble(frame, fixed, frame.len() * 8);
        };
        let s = &mut self.d.s;
        s.out_channels = s.channels;
        s.out_mode = (s.channel_mode, s.lfe_on);
        let offset = if s.frame_type == DEPENDENT { MAX_CHANNELS } else { 0 };
        let (blocks, bits) = (s.num_blocks, frame.len() * 8);
        for blk in 0..blocks {
            let start = self.save();
            // The first block holds the hybrid transform's coefficients for all of them.
            let budget = at + if blk == 0 && blocks > 1 { (bits - at) * 6 / 10 } else { (bits - at) / (blocks - blk) };
            let (mut tries, mut over) = (0, 0);
            at = loop {
                self.load(&start);
                let mut b = Bits::new(frame);
                b.set_pos(at);
                let done = self.d.block(&mut b, blk, offset);
                let end = b.count();
                if done.is_ok() && end <= budget {
                    break end;
                }
                tries += 1;
                over += (end > budget) as usize;
                if tries > 3000 || over > 400 {
                    return false;
                }
                // Too long: from anywhere on, which leaves what was mended before that.
                let (from, to) = if end > budget {
                    (at + self.rng.below(end.min(bits) - at), bits)
                } else if tries % 500 == 0 {
                    (at, bits)
                } else {
                    // (Delta bit allocation is only found wrong after all of it.)
                    let back = if self.rng.below(6) == 0 { 600 } else { 24 };
                    (end.saturating_sub(1 + self.rng.below(back)).max(at), end)
                };
                self.scramble(frame, from, to);
            };
            self.count(blk);
        }
        self.used.frames += 1;
        self.used.few_blocks += (blocks < 6) as usize;
        self.used.dependent += (offset > 0) as usize;
        true
    }

    fn count(&mut self, blk: usize) {
        let (s, u) = (&self.d.s, &mut self.used);
        let main = 1..=s.fbw;
        let any = |x: &[bool]| x.contains(&true) as usize;
        u.blocks += 1;
        u.short += any(&s.block_switch[main.clone()]);
        u.different_lengths += (any(&s.block_switch[main.clone()]) == 1 && s.block_switch[main.clone()].contains(&false)) as usize;
        u.no_dither += s.dither[main.clone()].contains(&false) as usize;
        u.coupling += s.cpl_in_use[blk] as usize;
        u.coupling_with_extension += (s.cpl_in_use[blk] && s.spx_in_use) as usize;
        u.phase += (s.cpl_in_use[blk] && s.phase_flags_in_use) as usize;
        u.rematrix += (s.channel_mode == STEREO && s.rematrixing_flags[..s.num_rematrixing_bands].contains(&true)) as usize;
        u.delta_allocation += s.dba_mode[main.clone()].contains(&DBA_NEW) as usize;
        u.reused_exponents += s.exp_strategy[blk][main.clone()].contains(&REUSE) as usize;
        u.extension += s.spx_in_use as usize;
        u.attenuation += (s.spx_in_use && main.clone().any(|c| s.uses_spx[c] && s.spx_atten_code[c] >= 0)) as usize;
        u.hybrid += any(&s.uses_aht[main]);
        u.hybrid_coupling += s.uses_aht[CPL] as usize;
        u.hybrid_lfe += (s.lfe_on && s.uses_aht[s.lfe_ch]) as usize;
    }

    /// AC-3: `code` is the frame size code, `id` the bitstream's.
    fn ac3(&mut self, mode: u32, lfe: bool, rate: u32, code: u32, id: u32) -> Vec<u8> {
        let crc = self.rng.next() >> 16;
        let mut head = vec![(0x0B77, 16), (crc, 16), (rate, 2), (code, 6), (id, 5), (self.rng.next() & 7, 3), (mode, 3)];
        if mode == 2 || (mode & 1 != 0 && mode != 1) {
            head.push((self.rng.next() & 3, 2));
        }
        if mode & 4 != 0 {
            head.push((self.rng.next() & 3, 2));
        }
        head.push((lfe as u32, 1));
        self.frame(&head, FRAME_SIZE[code as usize][rate as usize] as usize * 2)
    }

    /// E-AC-3: `kind` the stream type, `map` the channels of a dependent frame.
    #[allow(clippy::too_many_arguments)]
    fn eac3(&mut self, kind: u32, mode: u32, lfe: bool, rate: u32, blocks: u32, size: usize, map: Option<u32>) -> Vec<u8> {
        let mut head = vec![(0x0B77, 16), (kind, 2), (0, 3), (size as u32 / 2 - 1, 11), (rate, 2), (blocks, 2), (mode, 3), (lfe as u32, 1), (11 + self.rng.next() % 6, 5)];
        for _ in 0..if mode == 0 { 2 } else { 1 } {
            head.extend([(self.rng.next() & 31, 5), (0, 1)]);
        }
        if let Some(map) = map {
            head.extend([(1, 1), (map, 16)]);
        }
        self.frame(&head, size)
    }
}

fn rounds() -> usize {
    std::env::var("CAPTARE_TEST_ROUNDS").ok().and_then(|r| r.parse().ok()).unwrap_or(1)
}

#[test]
fn made_streams_like_ffmpeg() {
    let Some(ff) = reftool::ffmpeg() else { return };
    let seed = std::env::var("CAPTARE_TEST_SEED").ok().and_then(|s| s.parse().ok()).unwrap_or(1u64);
    let mut m = Maker { rng: Rng(seed.wrapping_mul(0x9E3779B97F4A7C15)), d: Ac3Decoder::new(), used: Used::default() };
    let (mut failed, mut files, mut samples) = (Vec::new(), 0, 0);
    // Channels a dependent frame adds: (mode, LFE, map).
    let more = [(2, false, 1 << 9), (2, false, 1 << 10), (1, false, 1 << 8), (1, true, 1 << 8 | 1), (1, false, 1 << 7), (2, false, 1 << 4), (4, false, 1 << 9 | 1 << 3), (2, true, 1 << 12 | 1 << 11 | 1 << 1), (6, true, 1 << 9 | 1 << 4 | 1)];
    for round in 0..rounds() {
        for mode in 0..8u32 {
            for lfe in [false, true] {
                let rate = m.rng.next() % 3;
                // AC-3, also at half and quarter rates and in the alternate syntax; then E-AC-3
                // of 6, 3, 2 and 1 blocks, alone and with more channels.
                for kind in 0..8 {
                    m.d = Ac3Decoder::new();
                    let mut data = Vec::new();
                    let id = [8, 6, 9 + m.rng.next() % 2][kind.min(2)];
                    let dependent = more[m.rng.below(more.len())];
                    for _ in 0..4 {
                        if kind < 3 {
                            // (Many channels seldom fit small frames.)
                            let code = if mode < 3 { 26 + m.rng.next() % 12 } else { 32 + m.rng.next() % 6 };
                            data.extend(m.ac3(mode, lfe, rate, code, id));
                            continue;
                        }
                        let blocks = [3, 2, 1, 0, 3][kind - 3];
                        let n = [256, 512, 768, 1536][blocks as usize];
                        let size = (n * (1 + m.rng.below(2)) + 2 * m.rng.below(200) + 400).min(4096);
                        let stream = if kind == 7 || m.rng.below(4) > 0 { 0 } else { 2 };
                        data.extend(m.eac3(stream, mode, lfe, rate, blocks, size, None));
                        if kind == 7 {
                            let (mode, lfe, map) = dependent;
                            data.extend(m.eac3(1, mode, lfe, rate, blocks, 2048, Some(map)));
                        }
                    }
                    let format = if kind < 3 { "ac3" } else { "eac3" };
                    let f = ff.file(&format!("{round}_{mode}_{lfe}_{kind}_{rate}.{format}"), &data);
                    files += 1;
                    match compare(&f, format) {
                        Ok(n) => samples += n,
                        Err(e) => failed.push(format!("{e}{}", if kind == 7 { format!(" {dependent:x?}") } else { String::new() })),
                    }
                }
            }
        }
    }
    eprintln!("{files} files, {samples} samples, {:#?}", m.used);
    if let Some(keep) = std::env::var_os("CAPTARE_TEST_KEEP") {
        for f in std::fs::read_dir(ff.dir.path()).unwrap().flatten() {
            let _ = std::fs::copy(f.path(), std::path::Path::new(&keep).join(f.file_name()));
        }
    }
    assert!(failed.is_empty(), "{} of {files} differ:\n{}", failed.len(), failed.join("\n"));
    let u = &m.used;
    for n in [u.different_lengths, u.no_dither, u.coupling, u.coupling_with_extension, u.phase, u.rematrix, u.delta_allocation, u.reused_exponents, u.extension, u.attenuation, u.hybrid, u.hybrid_coupling, u.hybrid_lfe, u.dependent, u.few_blocks] {
        assert!(n > 0, "something was not tried: {u:#?}");
    }
}

/// Broken frames give what FFmpeg gives for them, sample for sample: the blocks before the
/// damage, then the last one again. Bytes anywhere but in the headers are changed, so the
/// same frames are found.
#[test]
fn damage_like_ffmpeg() {
    let Some(ff) = reftool::ffmpeg() else { return };
    let mut rng = Rng(0x2545F4914F6CDD1D);
    let (mut failed, mut broken) = (Vec::new(), 0);
    for (i, (codec, layout, bits)) in [("ac3", "mono", "96k"), ("ac3", "stereo", "192k"), ("ac3", "5.1(side)", "384k"), ("eac3", "stereo", "128k"), ("eac3", "3.0", "192k"), ("eac3", "5.1(side)", "256k")].into_iter().enumerate() {
        let f = ff.path(&format!("{i}.{codec}"));
        let source = format!("anoisesrc=r=48000:a=0.4:d=2,aformat=channel_layouts={layout}");
        ff.run(&["-v", "error", "-f", "lavfi", "-i", &source, "-c:a", codec, "-b:a", bits, &f]);
        let good = std::fs::read(&f).unwrap();
        for round in 0..12 * rounds() {
            let mut data = good.clone();
            let mut at = 0;
            let mut n = 0;
            while let Ok(h) = Header::parse(&mut Bits::new(&data[at..])) {
                let frame = &mut data[at..][..h.frame_size];
                // The first frame stays whole: FFmpeg takes the format from it.
                if n > 0 && rng.below(3) == 0 {
                    for _ in 0..1 + rng.below(1 + round) {
                        let k = 12 + rng.below(frame.len() - 12);
                        frame[k] = rng.next() as u8;
                    }
                    broken += 1;
                }
                at += h.frame_size;
                n += 1;
                if at >= good.len() {
                    break;
                }
            }
            let f = ff.file(&format!("{i}_{round}.{codec}"), &data);
            if let Err(e) = compare(&f, codec) {
                failed.push(e);
            }
        }
    }
    eprintln!("{broken} changed frames");
    assert!(failed.is_empty(), "{} differ:\n{}", failed.len(), failed.join("\n"));
}

/// Anything at all as a packet, whole frames with bytes changed anywhere, cut and joined:
/// samples or an error, never a panic, and never more than the packet can hold.
#[test]
fn anything_is_harmless() {
    let mut m = Maker { rng: Rng(0x9E3779B97F4A7C15), d: Ac3Decoder::new(), used: Used::default() };
    let mut whole = vec![m.ac3(7, true, 0, 37, 8), m.ac3(2, false, 1, 30, 6)];
    for (kind, mode, map) in [(0, 7, None), (1, 2, Some(1 << 9)), (0, 2, None)] {
        whole.push(m.eac3(kind, mode, kind == 0, 0, 3, 2048, map));
    }
    let mut d = Ac3Decoder::new();
    let mut given = 0;
    for round in 0..20_000 * rounds() {
        let mut p = Vec::new();
        for _ in 0..1 + m.rng.below(3) {
            let f = &whole[m.rng.below(whole.len())];
            p.extend_from_slice(if m.rng.below(4) == 0 { &f[..m.rng.below(f.len())] } else { f });
        }
        for _ in 0..m.rng.below(12) {
            let n = if m.rng.below(2) == 0 { p.len().min(64) } else { p.len() };
            if n > 0 {
                let k = m.rng.below(n);
                p[k] = m.rng.next() as u8;
            }
        }
        if round % 16 == 0 {
            p.iter_mut().skip(2).for_each(|b| *b = m.rng.next() as u8);
        }
        if let Ok(s) = d.decode(&p) {
            assert!(s.len() <= p.len() / 2 * MAX_OUT * BLOCK * 6, "{} samples of {} bytes", s.len(), p.len());
            given += !s.is_empty() as usize;
        }
        let _ = packet_samples(&p);
        if round % 1000 == 0 {
            d.flush();
        }
    }
    assert!(given > 1000, "{given}");
}
