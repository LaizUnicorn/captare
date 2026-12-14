//! Tests of the JPEG 2000 decoder against OpenJPEG 2.5.3's own output.
//!
//! The corpus tests need reference files made with OpenJPEG (`.opjd` dumps of the decoded
//! image, or `.mustfail` markers for files OpenJPEG refuses); they run when
//! `CAPTARE_JP2_CORPUS` (and `CAPTARE_JP2_DAMAGED`) name the folders holding them.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use super::{decode, Image};

/// Pixel limit for the reference folders: far above the largest corpus image (1.6 M pixels).
const MAX_PIXELS: u64 = 1 << 26;
/// Pixel limit for damaged variants, whose headers may claim huge sizes.
const ROBUST_MAX_PIXELS: u64 = 1 << 22;

/// A decoded image as OpenJPEG's dump tool wrote it.
struct Reference {
    color_space: i32,
    bounds: [u32; 4],
    comps: Vec<([u32; 9], Vec<i32>)>,
}

fn u32_at(d: &[u8], off: usize) -> Option<u32> {
    d.get(off..off + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

fn parse_reference(d: &[u8]) -> Option<Reference> {
    if d.get(0..4)? != b"OPJD" {
        return None;
    }
    let numcomps = u32_at(d, 4)? as usize;
    let color_space = u32_at(d, 8)? as i32;
    let bounds = [u32_at(d, 12)?, u32_at(d, 16)?, u32_at(d, 20)?, u32_at(d, 24)?];
    let mut off = 28;
    let mut heads = Vec::with_capacity(numcomps);
    for _ in 0..numcomps {
        let mut v = [0u32; 9];
        for (k, x) in v.iter_mut().enumerate() {
            *x = u32_at(d, off + 4 * k)?;
        }
        off += 36;
        heads.push(v);
    }
    let mut comps = Vec::with_capacity(numcomps);
    for v in heads {
        let n = v[2] as usize * v[3] as usize;
        let mut data = Vec::with_capacity(n);
        for k in 0..n {
            data.push(u32_at(d, off + 4 * k)? as i32);
        }
        off += 4 * n;
        comps.push((v, data));
    }
    Some(Reference { color_space, bounds, comps })
}

/// Compares our image with the reference; `None` when identical, else a description of the
/// first difference.
fn compare(ours: &Image, r: &Reference) -> Option<String> {
    let cs = ours.color_space.to_i32();
    if cs != r.color_space {
        return Some(format!("color space {cs} vs {}", r.color_space));
    }
    let b = [ours.x0, ours.y0, ours.x1, ours.y1];
    if b != r.bounds {
        return Some(format!("bounds {b:?} vs {:?}", r.bounds));
    }
    if ours.comps.len() != r.comps.len() {
        return Some(format!("{} components vs {}", ours.comps.len(), r.comps.len()));
    }
    for (i, (c, (h, data))) in ours.comps.iter().zip(&r.comps).enumerate() {
        let head = [c.dx, c.dy, c.w, c.h, c.x0, c.y0, c.prec, u32::from(c.sgnd), u32::from(c.alpha)];
        if head != *h {
            return Some(format!("component {i} header {head:?} vs {h:?}"));
        }
        if c.data.len() != data.len() {
            return Some(format!("component {i}: {} samples vs {}", c.data.len(), data.len()));
        }
        let w = c.w.max(1) as usize;
        let mut first = None;
        let mut count = 0usize;
        let mut max_diff = 0i64;
        for (k, (a, e)) in c.data.iter().zip(data).enumerate() {
            if a != e {
                count += 1;
                max_diff = max_diff.max((i64::from(*a) - i64::from(*e)).abs());
                if first.is_none() {
                    first = Some((k % w, k / w, *a, *e));
                }
            }
        }
        if let Some((x, y, a, e)) = first {
            return Some(format!(
                "first diff: comp {i}, x {x}, y {y}, ours {a} vs theirs {e}; {count} differing, max abs diff {max_diff}"
            ));
        }
    }
    None
}

/// The input files of a reference folder with their expected outcome.
fn cases(dir: &Path) -> Vec<(PathBuf, Option<PathBuf>)> {
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir)
        .expect("read reference folder")
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| matches!(p.extension().and_then(|e| e.to_str()), Some("j2k") | Some("jp2")))
        .collect();
    files.sort();
    files
        .into_iter()
        .filter_map(|p| {
            let name = p.file_name()?.to_string_lossy().into_owned();
            let opjd = dir.join(format!("{name}.opjd"));
            let fail = dir.join(format!("{name}.mustfail"));
            if opjd.exists() {
                Some((p, Some(opjd)))
            } else if fail.exists() {
                Some((p, None))
            } else {
                None
            }
        })
        .collect()
}

/// Runs a reference folder; returns (matched, total, failure lines).
fn run_folder(dir: &Path) -> (usize, usize, Vec<String>) {
    let mut ok = 0;
    let mut bad = Vec::new();
    let list = cases(dir);
    let start = Instant::now();
    for (input, expected) in &list {
        let name = input.file_name().unwrap().to_string_lossy().into_owned();
        let data = std::fs::read(input).expect("read input");
        let t = Instant::now();
        let result = decode(&data, MAX_PIXELS);
        let elapsed = t.elapsed();
        let line = match (expected, result) {
            (None, Err(_)) => {
                ok += 1;
                format!("{name}: ok (refused) {:.1} ms", elapsed.as_secs_f64() * 1000.0)
            }
            (None, Ok(_)) => {
                let l = format!("{name}: decoded, but OpenJPEG refuses it");
                bad.push(l.clone());
                l
            }
            (Some(_), Err(e)) => {
                let l = format!("{name}: refused ({e:#}), but OpenJPEG decodes it");
                bad.push(l.clone());
                l
            }
            (Some(r), Ok(img)) => {
                let rd = std::fs::read(r).expect("read reference");
                match parse_reference(&rd) {
                    None => {
                        let l = format!("{name}: unreadable reference");
                        bad.push(l.clone());
                        l
                    }
                    Some(reference) => match compare(&img, &reference) {
                        None => {
                            ok += 1;
                            format!("{name}: ok {:.1} ms", elapsed.as_secs_f64() * 1000.0)
                        }
                        Some(diff) => {
                            let l = format!("{name}: {diff}");
                            bad.push(l.clone());
                            l
                        }
                    },
                }
            }
        };
        println!("{line}");
    }
    println!(
        "{}: {ok}/{} matched in {:.2} s",
        dir.display(),
        list.len(),
        start.elapsed().as_secs_f64()
    );
    (ok, list.len(), bad)
}

#[test]
fn corpus_matches_openjpeg() {
    let Ok(dir) = std::env::var("CAPTARE_JP2_CORPUS") else {
        println!("skipped: CAPTARE_JP2_CORPUS is not set");
        return;
    };
    let (ok, total, bad) = run_folder(Path::new(&dir));
    assert!(total > 0, "no reference files found in {dir}");
    assert!(bad.is_empty(), "{} of {total} files differ from OpenJPEG:\n{}", total - ok, bad.join("\n"));
}

#[test]
fn damaged_matches_openjpeg() {
    let Ok(dir) = std::env::var("CAPTARE_JP2_DAMAGED") else {
        println!("skipped: CAPTARE_JP2_DAMAGED is not set");
        return;
    };
    let (ok, total, bad) = run_folder(Path::new(&dir));
    assert!(total > 0, "no reference files found in {dir}");
    assert!(bad.is_empty(), "{} of {total} files differ from OpenJPEG:\n{}", total - ok, bad.join("\n"));
}

/// Small deterministic generator for the robustness variants.
struct XorShift(u64);

impl XorShift {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }
}

#[test]
fn damaged_input_never_panics() {
    let Ok(dir) = std::env::var("CAPTARE_JP2_CORPUS") else {
        println!("skipped: CAPTARE_JP2_CORPUS is not set");
        return;
    };
    // CAPTARE_JP2_ROBUST_ALL=1 widens the run to every small corpus file (a long run).
    let all = std::env::var("CAPTARE_JP2_ROBUST_ALL").is_ok();
    let mut names: Vec<String> = [
        "rgb-lossless.j2k",
        "rgb-lossy.jp2",
        "grey16-lossy.j2k",
        "tiny-lossless.jp2",
        "mode8-97.j2k",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    if all {
        names = cases(Path::new(&dir))
            .into_iter()
            .filter(|(p, _)| std::fs::metadata(p).map(|m| m.len() < 100_000).unwrap_or(false))
            .map(|(p, _)| p.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
    }
    let flips = if all { 1000 } else { 400 };
    let bound = Duration::from_secs(if cfg!(debug_assertions) { 60 } else { 10 });
    let mut rng = XorShift(0x9e37_79b9_7f4a_7c15);
    let mut variants = 0usize;
    let mut decoded = 0usize;
    let mut slowest = Duration::ZERO;
    let start = Instant::now();
    for name in &names {
        let path = Path::new(&dir).join(name);
        let Ok(orig) = std::fs::read(&path) else {
            println!("{name}: missing, skipped");
            continue;
        };
        let mut inputs: Vec<(String, Vec<u8>)> = Vec::new();
        // Truncations: every length near the start, then spread over the file.
        let n = orig.len();
        let mut lens: Vec<usize> = (0..n.min(200)).collect();
        for k in 0..200 {
            lens.push(n * k / 200);
        }
        lens.sort_unstable();
        lens.dedup();
        for l in lens {
            inputs.push((format!("{name} cut {l}"), orig[..l].to_vec()));
        }
        // Byte changes: 1 to 4 random bytes set to random values.
        for v in 0..flips {
            let mut d = orig.clone();
            let changes = 1 + (rng.next() % 4) as usize;
            for _ in 0..changes {
                let at = (rng.next() % n as u64) as usize;
                d[at] = rng.next() as u8;
            }
            inputs.push((format!("{name} flip {v}"), d));
        }
        for (label, d) in inputs {
            variants += 1;
            let t = Instant::now();
            if all {
                eprintln!("{label}");
            }
            let r = std::panic::catch_unwind(|| decode(&d, ROBUST_MAX_PIXELS).is_ok());
            let el = t.elapsed();
            slowest = slowest.max(el);
            match r {
                Ok(ok) => decoded += usize::from(ok),
                Err(_) => panic!("{label}: decoder panicked"),
            }
            assert!(el < bound, "{label}: took {el:?}");
        }
    }
    println!(
        "robustness: {variants} variants, {decoded} decoded, slowest {:.1} ms, total {:.2} s",
        slowest.as_secs_f64() * 1000.0,
        start.elapsed().as_secs_f64()
    );
}

#[test]
fn garbage_is_refused() {
    assert!(decode(&[], MAX_PIXELS).is_err());
    assert!(decode(&[0xff, 0x4f], MAX_PIXELS).is_err());
    assert!(decode(&[0xff, 0x4f, 0xff, 0x51, 0, 2], MAX_PIXELS).is_err());
    assert!(decode(b"not a jpeg 2000 file", MAX_PIXELS).is_err());
}

/// Small files kept in the repository (made with OpenJPEG 2.5.3's opj_compress from
/// synthetic pictures) with the FNV-1a 64 hash of OpenJPEG's decode of each, in the `.opjd`
/// layout above; `None` where OpenJPEG refuses the file. Runs everywhere, CI included.
const SAMPLES: &[(&str, Option<u64>)] = &[
    ("5comp-97.j2k", Some(0x0071092dc1e3557f)),
    ("bits1-jp2.jp2", Some(0x53bb1f7203b2e9a6)),
    ("ga-lossy.jp2", Some(0x7a7427be278be557)),
    ("grey16.jp2", Some(0xe2266250d4b66285)),
    ("layers.j2k", Some(0x414b6dd273732a55)),
    ("mct97.jp2", Some(0xfdccf8a42ac653b6)),
    ("modes63-97.j2k", Some(0xe5be1a085ff80a7f)),
    ("offset.j2k", Some(0xa084417a277f9503)),
    ("pal-97.jp2", Some(0xf22da5ffc981cdff)),
    ("pal-swapped.jp2", None),
    ("precincts.j2k", Some(0x414b6dd273732a55)),
    ("raw16s-97.j2k", Some(0xa30f118240cc97e6)),
    ("rgba-lossy.jp2", Some(0x3bf3fbc5b90af425)),
    ("roi.j2k", Some(0x7d8f52dfe7f45a0a)),
    ("rpcl-tiles.j2k", Some(0x414b6dd273732a55)),
    ("sop-eph.j2k", Some(0x7b113407bbe5b607)),
    ("tileparts.j2k", Some(0x414b6dd273732a55)),
    ("tiles.j2k", Some(0x414b6dd273732a55)),
    ("tiny-lossless.jp2", Some(0x7489a8a21f1de8c7)),
    ("ycc420-97.j2k", Some(0xcec0e3f7ae97cd51)),
];

/// The image in the `.opjd` layout `parse_reference` reads.
fn opjd_bytes(img: &Image) -> Vec<u8> {
    let mut out = b"OPJD".to_vec();
    let put = |v: u32, out: &mut Vec<u8>| out.extend_from_slice(&v.to_le_bytes());
    put(img.comps.len() as u32, &mut out);
    put(img.color_space.to_i32() as u32, &mut out);
    for v in [img.x0, img.y0, img.x1, img.y1] {
        put(v, &mut out);
    }
    for c in &img.comps {
        for v in [c.dx, c.dy, c.w, c.h, c.x0, c.y0, c.prec, u32::from(c.sgnd), u32::from(c.alpha)] {
            put(v, &mut out);
        }
    }
    for c in &img.comps {
        for &s in &c.data {
            put(s as u32, &mut out);
        }
    }
    out
}

fn fnv1a64(data: &[u8]) -> u64 {
    data.iter().fold(0xcbf2_9ce4_8422_2325, |h, &b| (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3))
}

#[test]
fn committed_samples_match_openjpeg() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/jpeg2000/testdata");
    for &(name, want) in SAMPLES {
        let data = std::fs::read(dir.join(name)).unwrap_or_else(|e| panic!("{name}: {e}"));
        match (decode(&data, MAX_PIXELS), want) {
            (Ok(img), Some(h)) => assert_eq!(fnv1a64(&opjd_bytes(&img)), h, "{name}: differs from OpenJPEG"),
            (Err(e), Some(_)) => panic!("{name}: OpenJPEG decodes it, we refused: {e:#}"),
            (Ok(_), None) => panic!("{name}: OpenJPEG refuses it, we decoded it"),
            (Err(_), None) => {}
        }
    }
}
