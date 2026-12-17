//! Against the reference ffmpeg (env `CAPTARE_REF_FFMPEG`), bit for bit with its plain C code
//! (`-cpuflags 0`): files its encoders make, and streams made here out of random bits that obey
//! the syntax. These use what the encoders never do: floor 0, residues 0 and 1, several submaps,
//! odd codebooks, every pair of block sizes. And damage: never a panic, and FFmpeg's samples.

use super::dec::Decoder;
use crate::audio::resample::ch;
use crate::demux::any::Demuxer;
use crate::filter::reftool::{self, RefFfmpeg};
use crate::types::{Codec, Packet, Rational, Track, TrackKind};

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

    fn one_in(&mut self, n: usize) -> bool {
        self.below(n) == 0
    }
}

/// Writes bits as Vorbis has them, the lowest first.
#[derive(Default)]
struct Writer(Vec<bool>);

impl Writer {
    fn put(&mut self, v: usize, n: u32) {
        self.0.extend((0..n).map(|i| v >> i & 1 == 1));
    }

    /// `kind`: the packet's, with "vorbis" behind it.
    fn header(kind: usize) -> Writer {
        let mut w = Writer::default();
        w.put(kind, 8);
        b"vorbis".iter().for_each(|c| w.put(*c as usize, 8));
        w
    }

    fn bytes(&self) -> Vec<u8> {
        self.0.chunks(8).map(|c| c.iter().enumerate().fold(0, |b, (i, v)| b | (*v as u8) << i)).collect()
    }
}

fn ilog(n: usize) -> u32 {
    usize::BITS - n.leading_zeros()
}

/// What the made streams had.
#[derive(Debug, Default)]
struct Used {
    floor0: usize,
    floor0_odd: usize,
    floor1: usize,
    residue: [usize; 3],
    submaps: usize,
    coupled: usize,
    ordered: usize,
    sparse: usize,
    alone: usize,
    long_codes: usize,
    beyond: usize,
    sequence: usize,
    /// Packets decoded and refused, and whole streams refused.
    good: usize,
    bad: usize,
    refused: usize,
}

/// The lengths of a whole set of `n` codes.
fn lengths(r: &mut Rng, n: usize) -> Vec<usize> {
    let mut l = vec![0usize];
    let deep = r.one_in(6);
    while l.len() < n {
        let i = if deep && l.len() < 30 { l.len() - 1 } else { r.below(l.len()) };
        if l[i] < 31 {
            l[i] += 1;
            l.push(l[i]);
        }
    }
    // (A single code takes a bit too.)
    l.iter_mut().for_each(|b| *b = (*b).max(1));
    for i in 0..l.len() {
        l.swap(i, r.below(n));
    }
    l
}

/// A codebook: `values` with vectors. Gives its dimensions.
fn book(w: &mut Writer, r: &mut Rng, u: &mut Used, most: usize, dims: usize, values: bool) {
    w.put(0x564342, 24);
    w.put(dims, 16);
    let n = if r.one_in(12) { 1 } else { 2 + r.below(most.max(3) - 2) };
    let mut l = lengths(r, n);
    u.alone += (n == 1) as usize;
    u.long_codes += (l.iter().max() > Some(&16)) as usize;
    let entries = match r.below(3) {
        0 => {
            l.sort();
            u.ordered += 1;
            w.put(n, 24);
            w.put(1, 1);
            w.put(l[0] - 1, 5);
            let (mut at, mut len) = (0, l[0]);
            while at < n {
                let count = l.iter().filter(|x| **x == len).count();
                w.put(count, ilog(n - at));
                at += count;
                len += 1;
            }
            n
        }
        1 => {
            w.put(n, 24);
            w.put(0, 2);
            l.iter().for_each(|b| w.put(b - 1, 5));
            n
        }
        _ => {
            u.sparse += 1;
            let mut all: Vec<Option<usize>> = Vec::new();
            for b in l {
                while r.one_in(3) {
                    all.push(None);
                }
                all.push(Some(b));
            }
            w.put(all.len(), 24);
            w.put(0, 1);
            w.put(1, 1);
            for b in &all {
                w.put(b.is_some() as usize, 1);
                if let Some(b) = b {
                    w.put(b - 1, 5);
                }
            }
            all.len()
        }
    };
    w.put(values as usize, 4);
    if values {
        let root = (1..).take_while(|v: &usize| v.pow(dims as u32) <= entries).last().unwrap_or(1);
        let bits = 1 + r.below(6);
        // A mantissa of 21 bits, an exponent that 788 is taken from, and the sign.
        let float = |r: &mut Rng, e: usize, sign: bool| r.below(1 << 21) | (788 - 21 + e) << 21 | (sign as usize) << 31;
        w.put(float(r, 3, true), 32);
        w.put(float(r, 0, r.0 & 64 == 0), 32);
        w.put(bits - 1, 4);
        let sequence = r.one_in(3);
        u.sequence += sequence as usize;
        w.put(sequence as usize, 1);
        (0..root).for_each(|_| w.put(r.below(1 << bits), bits as u32));
    }
}

/// The headers of a stream of random make.
fn headers(r: &mut Rng, u: &mut Used, channels: usize, blocks: [u32; 2], rate: usize) -> ([Vec<u8>; 3], Vec<bool>) {
    let mut id = Writer::header(1);
    id.put(0, 32);
    id.put(channels, 8);
    id.put(rate, 32);
    (0..3).for_each(|_| id.put(0, 32));
    id.put(blocks[0] as usize, 4);
    id.put(blocks[1] as usize, 4);
    id.put(1, 1);

    let mut w = Writer::header(5);
    // Books of numbers for the floors and the classes, then with vectors.
    let (plain, vectors) = (2 + r.below(4), 2 + r.below(6));
    let books = plain + vectors;
    w.put(books - 1, 8);
    let mut dims = Vec::new();
    for i in 0..books {
        let (most, d) = if i < plain { (90, 1 + r.below(4)) } else { (300, [1, 2, 2, 4, 4, 8, 3, 5, 16][r.below(9)]) };
        dims.push(d);
        book(&mut w, r, u, most, d, i >= plain);
    }
    w.put(0, 6);
    w.put(0, 16);

    let floors = 1 + r.below(3);
    let old = r.one_in(3);
    w.put(floors - 1, 6);
    for _ in 0..floors {
        if old && r.one_in(2) {
            u.floor0 += 1;
            w.put(0, 16);
            let order = 1 + r.below(30);
            u.floor0_odd += order & 1;
            w.put(order, 8);
            w.put(rate.min(65535), 16);
            w.put(1 + r.below(600), 16);
            w.put([0, 4, 6, 8, 33, 8, 8, 8][r.below(8)], 6);
            w.put(40 + r.below(120), 8);
            let n = 1 + r.below(3);
            w.put(n - 1, 4);
            (0..n).for_each(|_| w.put(plain + r.below(vectors), 8));
            continue;
        }
        u.floor1 += 1;
        w.put(1, 16);
        let partitions = r.below(9);
        let classes: Vec<usize> = (0..partitions).map(|_| r.below(5)).collect();
        w.put(partitions, 5);
        classes.iter().for_each(|c| w.put(*c, 4));
        let mut points = 0;
        for c in 0..classes.iter().max().map_or(0, |m| m + 1) {
            let (d, sub) = (1 + r.below(4), r.below(4));
            points += d * classes.iter().filter(|x| **x == c).count();
            w.put(d - 1, 3);
            w.put(sub, 2);
            if sub > 0 {
                w.put(r.below(plain), 8);
            }
            (0..1 << sub).for_each(|_| w.put(if r.one_in(5) { 0 } else { 1 + r.below(plain) }, 8));
        }
        w.put(r.below(4), 2);
        // (A place for each, within the long block.)
        let bits = (blocks[1] - 1 - r.below(2) as u32).max(ilog(points + 2));
        w.put(bits as usize, 4);
        let mut given = vec![0];
        for _ in 0..points {
            let x = loop {
                let x = r.below(1 << bits);
                if !given.contains(&x) {
                    break x;
                }
            };
            given.push(x);
            w.put(x, bits);
        }
    }

    // Each size of block has residues and mappings of its own, which must fit.
    let sets = 1 + r.below(2);
    let kinds: Vec<(usize, usize)> = (0..2).flat_map(|long| (0..sets).map(move |_| (long, 0))).collect();
    let mut maps = Writer::default();
    let mut residues = Writer::default();
    let mut count = 0;
    for &(long, _) in &kinds {
        let submaps = if channels > 1 && r.one_in(3) { 2 + r.below(2) } else { 1 };
        u.submaps += (submaps > 1) as usize;
        let mux: Vec<usize> = (0..channels).map(|_| r.below(submaps)).collect();
        maps.put(0, 16);
        maps.put((submaps > 1) as usize, 1);
        if submaps > 1 {
            maps.put(submaps - 1, 4);
        }
        let steps = if channels > 1 { r.below(channels + 1) } else { 0 };
        maps.put((steps > 0) as usize, 1);
        if steps > 0 {
            u.coupled += 1;
            maps.put(steps - 1, 8);
            for _ in 0..steps {
                let m = r.below(channels);
                let a = if r.one_in(40) { m } else { (m + 1 + r.below(channels - 1)) % channels };
                maps.put(m, ilog(channels - 1));
                maps.put(a, ilog(channels - 1));
            }
        }
        maps.put(0, 2);
        if submaps > 1 {
            mux.iter().for_each(|m| maps.put(*m, 4));
        }
        for s in 0..submaps {
            let here = mux.iter().filter(|m| **m == s).count().max(1);
            let kind = r.below(3);
            u.residue[kind] += 1;
            let room = (1usize << (blocks[long] - 1)) * if kind == 2 { here } else { 1 };
            let size = [8, 16, 32, 48, 80, 15][r.below(6)].min(room);
            let begin = if r.one_in(3) { r.below(room / 2) } else { 0 };
            let mut end = begin + r.below(room - begin + 1);
            if r.one_in(5) {
                // As old versions of libvorbis wrote them.
                end = room + r.below(size / here + 1);
                u.beyond += 1;
            }
            residues.put(kind, 16);
            residues.put(begin, 24);
            residues.put(end, 24);
            residues.put(size - 1, 24);
            let classes = 1 + r.below(8);
            residues.put(classes - 1, 6);
            residues.put(r.below(plain), 8);
            let cascades: Vec<usize> = (0..classes).map(|_| r.below(256) & r.below(256)).collect();
            for c in &cascades {
                residues.put(c & 7, 3);
                residues.put((c >> 3 > 0) as usize, 1);
                if c >> 3 > 0 {
                    residues.put(c >> 3, 5);
                }
            }
            let books: u32 = cascades.iter().map(|c| c.count_ones()).sum();
            (0..books).for_each(|_| residues.put(plain + r.below(vectors), 8));
            maps.put(0, 8);
            maps.put(r.below(floors), 8);
            maps.put(count, 8);
            count += 1;
        }
    }
    w.put(count - 1, 6);
    w.0.extend(residues.0);
    w.put(kinds.len() - 1, 6);
    w.0.extend(maps.0);
    let modes: Vec<usize> = if r.one_in(8) { vec![r.below(kinds.len())] } else { (0..2 + r.below(4)).map(|_| r.below(kinds.len())).collect() };
    w.put(modes.len() - 1, 6);
    for m in &modes {
        w.put(kinds[*m].0, 1);
        w.put(0, 32);
        w.put(*m, 8);
    }
    w.put(1, 1);
    let comment = [&b"\x03vorbis"[..], &[0; 8], &[1]].concat();
    ([id.bytes(), comment, w.bytes()], modes.iter().map(|m| kinds[*m].0 == 1).collect())
}

/// The packets in Matroska, in the order given.
fn mkv(ff: &RefFfmpeg, name: &str, headers: &[Vec<u8>; 3], packets: &[Vec<u8>]) -> String {
    let lace = |n: usize| std::iter::repeat_n(255, n / 255).chain([(n % 255) as u8]);
    let private: Vec<u8> = [2].into_iter().chain(lace(headers[0].len())).chain(lace(headers[1].len())).chain(headers.concat()).collect();
    let (channels, rate) = (headers[0][11], u32::from_le_bytes(headers[0][12..16].try_into().unwrap()));
    let track = Track { codec: Codec::Vorbis, kind: TrackKind::Audio { sample_rate: rate, channels: channels as u16 }, time_base: Rational::new(1, 1000), extradata: private, duration: None, codec_tag: String::new() };
    let f = ff.path(name);
    let mut w = crate::mux::mkv::MkvWriter::create(f.as_ref(), &[track], false).unwrap();
    for (i, data) in packets.iter().enumerate() {
        w.write_packet(&Packet { track: 0, pts: i as i64 * 100, dts: i as i64 * 100, duration: 100, keyframe: true, data: data.clone() }).unwrap();
    }
    w.finish().unwrap();
    f
}

/// What our decoder makes of a Matroska file: the samples, and how many packets it took and
/// refused; `None` when it refuses the headers.
fn decode(path: &str) -> Option<(Vec<f32>, usize, usize)> {
    let mut demux = Demuxer::open(path.as_ref()).unwrap().unwrap();
    let headers = super::headers(&demux.tracks()[0].extradata)?;
    let mut d = Decoder::new(headers).map_err(|e| eprintln!("{path}: {e:#}")).ok()?;
    let (mut all, mut good, mut bad) = (Vec::new(), 0, 0);
    while let Some((p, discard)) = demux.next().unwrap() {
        match d.packet(&p.data) {
            Ok(s) => {
                // FFmpeg leaves out what the first gives.
                if good > 0 {
                    all.extend(&s[..s.len() - (discard as usize * d.channels() as usize).min(s.len())]);
                }
                good += 1;
            }
            Err(_) => bad += 1,
        }
    }
    Some((all, good, bad))
}

/// Compares a Matroska file with FFmpeg; what differs.
fn compare(path: &str, u: &mut Used) -> Result<usize, String> {
    let ours = decode(path);
    let exe = std::env::var_os("CAPTARE_REF_FFMPEG").unwrap_or_else(|| "ffmpeg".into());
    // (Not `run`: a file without sound is an error.)
    let out = std::process::Command::new(&exe).args(["-v", "quiet", "-nostdin", "-cpuflags", "0", "-i", path, "-f", "f32le", "-"]).output().expect("run ffmpeg").stdout;
    let theirs: Vec<f32> = out.as_chunks::<4>().0.iter().map(|c| f32::from_le_bytes(*c)).collect();
    let Some((ours, good, bad)) = ours else {
        u.refused += 1;
        return if theirs.is_empty() { Ok(0) } else { Err(format!("{path}: refused, FFmpeg gives {} samples", theirs.len())) };
    };
    (u.good, u.bad) = (u.good + good, u.bad + bad);
    let same = |a: &f32, b: &f32| a.to_bits() == (b + 0.0).to_bits() || a.is_nan() && b.is_nan();
    let at = ours.iter().zip(&theirs).position(|(a, b)| !same(a, b));
    if at.is_some() || ours.len() != theirs.len() {
        let worst = ours.iter().zip(&theirs).map(|(a, b)| (a - b).abs()).fold(0.0, f32::max);
        return Err(format!("{path}: {} samples for {}, first at {at:?}, worst {worst:e}", ours.len(), theirs.len()));
    }
    Ok(ours.len())
}

fn rounds() -> usize {
    std::env::var("CAPTARE_TEST_ROUNDS").ok().and_then(|r| r.parse().ok()).unwrap_or(1)
}

fn seed() -> u64 {
    std::env::var("CAPTARE_TEST_SEED").ok().and_then(|s| s.parse().ok()).unwrap_or(1u64).wrapping_mul(0x9E3779B97F4A7C15)
}

fn keep(ff: &RefFfmpeg) {
    if let Some(keep) = std::env::var_os("CAPTARE_TEST_KEEP") {
        for f in std::fs::read_dir(ff.dir.path()).unwrap().flatten() {
            let _ = std::fs::copy(f.path(), std::path::Path::new(&keep).join(f.file_name()));
        }
    }
}

/// A packet of random bits in mode `mode` of `modes`.
fn packet(r: &mut Rng, modes: &[bool], mode: usize, size: usize) -> Vec<u8> {
    let mut w = Writer::default();
    w.put(0, 1);
    w.put(mode, if modes.len() == 1 { 0 } else { ilog(modes.len() - 1) });
    if modes[mode] {
        w.put(r.below(4), 2);
    }
    while w.0.len() % 8 != 0 {
        w.put(r.below(2), 1);
    }
    let mut b = w.bytes();
    b.extend((0..size).map(|_| r.next() as u8));
    b
}

#[test]
fn made_streams_like_ffmpeg() {
    let Some(ff) = reftool::ffmpeg() else { return };
    let mut r = Rng(seed());
    let mut u = Used::default();
    let (mut failed, mut files, mut samples) = (Vec::new(), 0, 0);
    for round in 0..4 * rounds() {
        for short in 6..=13u32 {
            for long in short..=13 {
                let channels = [1, 2, 2, 3, 4, 5, 6, 7, 8, 11][r.below(10)];
                let rate = [8000, 22050, 44100, 48000, 96000][r.below(5)];
                let (h, modes) = headers(&mut r, &mut u, channels, [short, long], rate);
                let packets: Vec<Vec<u8>> = (0..8)
                    .map(|_| {
                        let mode = r.below(modes.len());
                        let size = r.below(channels << (if modes[mode] { long } else { short }) >> 2) + 8;
                        packet(&mut r, &modes, mode, size)
                    })
                    .collect();
                let f = mkv(&ff, &format!("{round}_{short}_{long}_{channels}.mkv"), &h, &packets);
                files += 1;
                match compare(&f, &mut u) {
                    Ok(n) => samples += n,
                    Err(e) => failed.push(e),
                }
            }
        }
    }
    eprintln!("{files} files, {samples} samples, {u:#?}");
    keep(&ff);
    assert!(failed.is_empty(), "{} of {files} differ:\n{}", failed.len(), failed.join("\n"));
    assert!(u.good > files && u.bad > 0 && u.refused < files / 4, "{u:?}");
    let [a, b, c] = u.residue;
    for n in [u.floor0, u.floor0_odd, u.floor1, a, b, c, u.submaps, u.coupled, u.ordered, u.sparse, u.alone, u.long_codes, u.beyond, u.sequence] {
        assert!(n > 0, "something was not tried: {u:#?}");
    }
}

/// libvorbis at every channel count and many rates and qualities, and FFmpeg's own encoder.
fn encoded(ff: &RefFfmpeg) -> Vec<String> {
    let mut files = Vec::new();
    let mut make = |source: String, args: &[&str]| {
        let f = ff.path(&format!("e{}.mkv", files.len()));
        ff.run(&[&["-v", "error", "-f", "lavfi", "-i", &source], args, &[&f]].concat());
        files.push(f);
    };
    let rates = [48000, 44100, 8000, 11025, 16000, 22050, 32000, 96000, 192000];
    for (i, layout) in ["mono", "stereo", "3.0", "quad", "5.0", "5.1", "6.1", "7.1", "stereo"].iter().enumerate() {
        for (j, q) in ["-1", "3", "10"].iter().enumerate() {
            let rate = rates[(i * 3 + j) % rates.len()];
            let n = [1, 2, 3, 4, 5, 6, 7, 8, 2][i];
            // Tones that come and go make for blocks of both sizes.
            let tones = (0..n).map(|c| format!("0.4*sin({}*t*(1+t))*gt(mod(t*{}\\,1)\\,0.6)+0.02*random({c})", 900 + 700 * c, 3 + c)).collect::<Vec<_>>().join("|");
            make(format!("aevalsrc='{tones}':s={rate}:d=2:c={layout}"), &["-c:a", "libvorbis", "-q:a", q]);
        }
    }
    make("aevalsrc='0.4*sin(900*t*(1+t))|0.3*sin(2000*t)':s=44100:d=2".into(), &["-c:a", "vorbis", "-strict", "-2"]);
    make("anoisesrc=r=48000:a=0.9:d=2,aformat=channel_layouts=stereo".into(), &["-c:a", "vorbis", "-strict", "-2", "-b:a", "200k"]);
    files
}

#[test]
fn encoded_like_ffmpeg() {
    let Some(ff) = reftool::ffmpeg() else { return };
    let mut u = Used::default();
    let results: Vec<_> = encoded(&ff).iter().map(|f| compare(f, &mut u)).collect();
    let failed: Vec<_> = results.iter().filter_map(|r| r.as_ref().err().cloned()).collect();
    eprintln!("{} files, {} samples", results.len(), results.iter().flatten().sum::<usize>());
    assert!(failed.is_empty(), "{} differ:\n{}", failed.len(), failed.join("\n"));
    assert!(u.bad == 0 && u.refused == 0, "{u:?}");
}

/// The packets of a Matroska file, and its headers.
fn packets(path: &str) -> ([Vec<u8>; 3], Vec<Vec<u8>>) {
    let mut d = Demuxer::open(path.as_ref()).unwrap().unwrap();
    let h = super::headers(&d.tracks()[0].extradata).unwrap().map(<[u8]>::to_vec);
    let mut all = Vec::new();
    while let Some((p, _)) = d.next().unwrap() {
        all.push(p.data);
    }
    (h, all)
}

/// Broken packets and headers give what FFmpeg gives for them.
#[test]
fn damage_like_ffmpeg() {
    let Some(ff) = reftool::ffmpeg() else { return };
    let mut r = Rng(seed() ^ 0x2545F4914F6CDD1D);
    let mut u = Used::default();
    let mut failed = Vec::new();
    let mut files = 0;
    for (i, f) in encoded(&ff).iter().enumerate().filter(|(i, _)| i % 3 != 1) {
        let (good, all) = packets(f);
        for round in 0..6 * rounds() {
            let (mut h, mut all) = (good.clone(), all.clone());
            all.truncate(40);
            for p in &mut all {
                if r.one_in(3) {
                    for _ in 0..1 + r.below(3) {
                        let k = r.below(p.len());
                        p[k] = r.next() as u8;
                    }
                    if r.one_in(3) {
                        p.truncate(1 + r.below(p.len()));
                    }
                }
                // (Not a header: those may begin another stream.)
                p[0] &= !1;
            }
            if round % 3 == 2 {
                let k = 7 + r.below(h[2].len() - 7);
                h[2][k] ^= 1 << r.below(8);
            }
            let f = mkv(&ff, &format!("d{i}_{round}.mkv"), &h, &all);
            files += 1;
            if let Err(e) = compare(&f, &mut u) {
                failed.push(e);
            }
        }
    }
    eprintln!("{files} files, {u:?}");
    keep(&ff);
    assert!(failed.is_empty(), "{} differ:\n{}", failed.len(), failed.join("\n"));
    assert!(u.good > 1000 && u.refused < files, "{u:?}");
}

/// Anything at all as headers and packets: no panic, and only so much sound.
#[test]
fn anything_is_harmless() {
    let mut r = Rng(seed() ^ 77);
    let mut u = Used::default();
    let mut opened = 0;
    for _ in 0..400 * rounds() {
        let channels = 1 + r.below(9);
        let short = 6 + r.below(6) as u32;
        let blocks = [short, short + r.below(13 - short as usize) as u32];
        let (mut h, modes) = headers(&mut r, &mut u, channels, blocks, 48000);
        for _ in 0..r.below(4) {
            let k = r.below(h[2].len());
            h[2][k] = r.next() as u8;
        }
        if r.one_in(4) {
            let k = r.below(h[0].len());
            h[0][k] = r.next() as u8;
        }
        if r.one_in(8) {
            let n = r.below(h[2].len());
            h[2].truncate(n);
        }
        let Ok(mut d) = Decoder::new([&h[0], &h[1], &h[2]]) else { continue };
        opened += 1;
        for i in 0..12 {
            let mut p = if r.one_in(4) { (0..r.below(50)).map(|_| r.next() as u8).collect() } else { packet(&mut r, &modes, 0, 300) };
            if r.one_in(6) {
                p.clear();
            }
            let n = d.decode(&p).len();
            assert!(n <= 8192 * d.channels() as usize && (i > 0 || n == 0), "{n} samples");
            if r.one_in(9) {
                d.flush();
                assert!(d.decode(&p).is_empty());
            }
        }
        assert!(d.channel_mask().count_ones() == d.channels() as u32 || d.channels() > 8 && d.channel_mask() == 0 || ch::vorbis_layout(1) == 0);
    }
    eprintln!("{opened} opened");
    assert!(opened > 50);
}
