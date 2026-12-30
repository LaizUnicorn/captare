//! Checks against the reference ffmpeg (env `CAPTARE_REF_FFMPEG`, else `ffmpeg` on PATH);
//! skipped with a message when neither runs.

use super::*;
use crate::types::Rational;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Instant;

const GIF_FILTER: &str = "split[a][b];[a]palettegen=stats_mode=diff[p];[b][p]paletteuse=dither=bayer:bayer_scale=5:diff_mode=rectangle";

fn ffmpeg() -> Option<PathBuf> {
    let cand = std::env::var_os("CAPTARE_REF_FFMPEG").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("ffmpeg"));
    match Command::new(&cand).arg("-version").output() {
        Ok(o) if o.status.success() => Some(cand),
        _ => {
            eprintln!("skipped: no reference ffmpeg (set CAPTARE_REF_FFMPEG or put ffmpeg on PATH)");
            None
        }
    }
}

fn run(ff: &Path, args: &[&str]) -> Vec<u8> {
    let o = Command::new(ff).args(["-hide_banner", "-v", "error", "-nostdin"]).args(args).output().expect("run ffmpeg");
    assert!(o.status.success(), "ffmpeg {args:?}: {}", String::from_utf8_lossy(&o.stderr));
    o.stdout
}

struct Clip {
    w: u32,
    h: u32,
    fps: i64,
    raw: Vec<u8>,
}

impl Clip {
    fn new(ff: &Path, lavfi: &str, w: u32, h: u32, fps: i64) -> Clip {
        let raw = run(ff, &["-f", "lavfi", "-i", lavfi, "-f", "rawvideo", "-pix_fmt", "bgra", "-"]);
        assert_eq!(raw.len() % (w as usize * h as usize * 4), 0);
        Clip { w, h, fps, raw }
    }

    fn frames(&self) -> impl Iterator<Item = anyhow::Result<VideoFrame>> + '_ {
        let n = self.w as usize * self.h as usize * 4;
        self.raw.chunks_exact(n).enumerate().map(move |(i, c)| Ok(VideoFrame::bgra(self.w, self.h, c.to_vec(), i as i64)))
    }

    fn count(&self) -> usize {
        self.raw.len() / (self.w as usize * self.h as usize * 4)
    }

    fn write_raw(&self, dir: &Path) -> PathBuf {
        let p = dir.join("in.raw");
        std::fs::write(&p, &self.raw).unwrap();
        p
    }

    fn input_args(&self, raw: &Path) -> Vec<String> {
        vec![
            "-f".into(),
            "rawvideo".into(),
            "-pix_fmt".into(),
            "bgra".into(),
            "-s".into(),
            format!("{}x{}", self.w, self.h),
            "-r".into(),
            self.fps.to_string(),
            "-i".into(),
            raw.to_string_lossy().into_owned(),
        ]
    }
}

fn decode_rgba(ff: &Path, file: &Path) -> Vec<u8> {
    run(ff, &["-i", &file.to_string_lossy(), "-fps_mode", "passthrough", "-f", "rawvideo", "-pix_fmt", "rgba", "-"])
}

/// Prints the GIF's blocks (for a diff when the bytes differ).
fn gif_blocks(d: &[u8]) -> Vec<String> {
    let mut out = vec![format!("screen {:?}", &d[..13])];
    let mut p = 13;
    if d[10] & 0x80 != 0 {
        p += 3 * (1 << ((d[10] & 7) + 1));
    }
    while p < d.len() {
        match d[p] {
            0x21 => {
                let lab = d[p + 1];
                p += 2;
                let start = p;
                if lab == 0xf9 {
                    out.push(format!("gce flags {} delay {} trans {}", d[p + 1], u16::from_le_bytes([d[p + 2], d[p + 3]]), d[p + 4]));
                }
                while d[p] != 0 {
                    p += d[p] as usize + 1;
                }
                // the application extension holds the loop count
                if lab == 0xff {
                    out.push(format!("app {:?}", &d[start..p]));
                }
                p += 1;
            }
            0x2c => {
                let v: Vec<u16> = (0..4).map(|i| u16::from_le_bytes([d[p + 1 + 2 * i], d[p + 2 + 2 * i]])).collect();
                let fl = d[p + 9];
                p += 10;
                if fl & 0x80 != 0 {
                    p += 3 * (1 << ((fl & 7) + 1));
                }
                p += 1;
                let start = p;
                while d[p] != 0 {
                    p += d[p] as usize + 1;
                }
                p += 1;
                out.push(format!("img {v:?} flags {fl} {} bytes", p - start));
            }
            0x3b => {
                out.push("trailer".into());
                p += 1;
            }
            b => {
                out.push(format!("? {b}"));
                break;
            }
        }
    }
    out
}

fn check_gif(ff: &Path, name: &str, clip: &Clip) {
    check_gif_within(ff, name, clip, None);
}

/// `colours` is `None` for a GIF that must be FFmpeg's byte for byte. Otherwise only its
/// colours may differ: by so many levels in a channel, in so many percent of the pixels.
fn check_gif_within(ff: &Path, name: &str, clip: &Clip, colours: Option<(u8, usize)>) {
    let dir = tempfile::tempdir().unwrap();
    let raw = clip.write_raw(dir.path());
    let ref_path = dir.path().join("ref.gif");
    let mut args = clip.input_args(&raw);
    let vf = format!("fps={},{GIF_FILTER}", clip.fps);
    args.extend(["-vf".into(), vf, "-loop".into(), "0".into(), "-f".into(), "gif".into(), "-y".into()]);
    args.push(ref_path.to_string_lossy().into_owned());
    let t = Instant::now();
    run(ff, &args.iter().map(|s| s.as_str()).collect::<Vec<_>>());
    let t_ff = t.elapsed();
    let reference = std::fs::read(&ref_path).unwrap();

    let t = Instant::now();
    let ours = encode_gif(Vec::new(), clip.w, clip.h, Rational::new(1, clip.fps), 1, || Ok(clip.frames())).unwrap();
    let t_ours = t.elapsed();
    eprintln!(
        "gif {name}: {} frames {}x{}, ours {} bytes in {:.3}s, ffmpeg {} bytes in {:.3}s (incl. process start, raw read)",
        clip.count(),
        clip.w,
        clip.h,
        ours.len(),
        t_ours.as_secs_f64(),
        reference.len(),
        t_ff.as_secs_f64()
    );
    if ours == reference {
        eprintln!("gif {name}: byte-identical");
        return;
    }
    let first = ours.iter().zip(reference.iter()).position(|(a, b)| a != b).unwrap_or(ours.len().min(reference.len()));
    eprintln!("gif {name}: first byte difference at {first}");
    let (bo, br) = (gif_blocks(&ours), gif_blocks(&reference));
    for (i, (a, b)) in bo.iter().zip(br.iter()).enumerate() {
        if a != b {
            eprintln!("  block {i}: ours {a} / ffmpeg {b}");
        }
    }
    let ours_path = dir.path().join("ours.gif");
    std::fs::write(&ours_path, &ours).unwrap();
    let (da, db) = (decode_rgba(ff, &ours_path), decode_rgba(ff, &ref_path));
    let Some((levels, percent)) = colours else {
        assert!(da == db, "gif {name}: decoded frames differ too");
        panic!("gif {name}: decoded frames match but the bytes differ");
    };
    // An image's line ends in its compressed size, which follows from the colours.
    let layout = |blocks: &[String]| {
        blocks.iter().map(|b| b.strip_suffix(" bytes").map_or(b.as_str(), |b| b.rsplit_once(' ').unwrap().0).to_string()).collect::<Vec<_>>()
    };
    assert_eq!(layout(&bo), layout(&br), "gif {name}: screen, loop, frames, delays or rectangles");
    assert_eq!(da.len(), db.len(), "gif {name}: decoded length");
    let (mut differing, mut largest) = (0, 0);
    for (a, b) in da.as_chunks::<4>().0.iter().zip(db.as_chunks::<4>().0) {
        assert_eq!(a[3], b[3], "gif {name}: transparency");
        let d = (0..3).map(|i| a[i].abs_diff(b[i])).max().unwrap();
        differing += usize::from(d > 0);
        largest = largest.max(d);
    }
    let found = format!("gif {name}: {differing} pixels differ, by up to {largest} levels");
    eprintln!("{found}");
    assert!(largest <= levels && differing * 100 <= da.len() / 4 * percent, "{found}");
}

#[test]
fn gif_matches_ffmpeg_testsrc2() {
    let Some(ff) = ffmpeg() else { return };
    let clip = Clip::new(&ff, "testsrc2=s=160x120:r=10:d=2", 160, 120, 10);
    check_gif(&ff, "testsrc2 160x120", &clip);
}

#[test]
fn gif_matches_ffmpeg_screen_like() {
    let Some(ff) = ffmpeg() else { return };
    let clip = Clip::new(
        &ff,
        "color=white:s=200x150:r=15:d=2,drawbox=x=10:y=10:w=60:h=8:color=gray:t=fill,drawbox=x=150:y=100:w=40:h=40:color=blue@0.5:t=3[bg];color=red:s=30x20:r=15[fg];[bg][fg]overlay=x='20+t*60':y='50+t*10':shortest=1",
        200,
        150,
        15,
    );
    check_gif(&ff, "screen-like 200x150", &clip);
}

#[test]
fn gif_matches_ffmpeg_odd_size() {
    let Some(ff) = ffmpeg() else { return };
    let clip = Clip::new(&ff, "testsrc=s=173x97:r=12:d=1.5", 173, 97, 12);
    check_gif(&ff, "testsrc 173x97", &clip);
}

#[test]
fn gif_matches_ffmpeg_static() {
    // identical frames: every later frame is a 1x1 transparent image
    let Some(ff) = ffmpeg() else { return };
    let clip = Clip::new(&ff, "smptebars=s=64x48:r=5:d=1", 64, 48, 5);
    check_gif(&ff, "static 64x48", &clip);
}

#[test]
fn gif_matches_ffmpeg_with_alpha() {
    // pixels under alpha 128 take the transparent index: the encoder's translucent path
    let Some(ff) = ffmpeg() else { return };
    let clip = Clip::new(
        &ff,
        "testsrc2=s=120x90:r=10:d=1.5,format=bgra,geq=r='r(X,Y)':g='g(X,Y)':b='b(X,Y)':a='if(lt(X,10+T*40),0,if(lt(Y,10),100,255))'",
        120,
        90,
        10,
    );
    // FFmpeg's Windows build sorts with a qsort that reorders colours with equal scores (here
    // the same RGB with another alpha), which moves a few of its palette's colours.
    check_gif_within(&ff, "alpha 120x90", &clip, cfg!(windows).then_some((22, 3)));
}

#[test]
#[ignore = "timing: cargo test --release -p captare-media --lib gif -- --ignored --nocapture"]
fn gif_speed_800x600() {
    let Some(ff) = ffmpeg() else { return };
    let clip = Clip::new(&ff, "testsrc2=s=800x600:r=25:d=4", 800, 600, 25);
    check_gif(&ff, "testsrc2 800x600", &clip);
}

/// The chunks of a PNG/APNG: (tag, data).
fn png_chunks(d: &[u8]) -> Vec<([u8; 4], Vec<u8>)> {
    assert_eq!(&d[..8], &[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a]);
    let mut p = 8;
    let mut v = Vec::new();
    while p + 12 <= d.len() {
        let n = u32::from_be_bytes(d[p..p + 4].try_into().unwrap()) as usize;
        let tag: [u8; 4] = d[p + 4..p + 8].try_into().unwrap();
        let data = d[p + 8..p + 8 + n].to_vec();
        let crc = u32::from_be_bytes(d[p + 8 + n..p + 12 + n].try_into().unwrap());
        assert_eq!(crc, crc32fast::hash(&d[p + 4..p + 8 + n]), "crc of {}", String::from_utf8_lossy(&tag));
        v.push((tag, data));
        p += 12 + n;
    }
    assert_eq!(p, d.len());
    v
}

/// The chunk tags with runs of IDAT / fdAT folded, and each fcTL's fields.
fn apng_summary(d: &[u8]) -> (Vec<String>, Vec<String>) {
    let mut tags: Vec<String> = Vec::new();
    let mut fctls = Vec::new();
    for (tag, data) in png_chunks(d) {
        let t = String::from_utf8_lossy(&tag).into_owned();
        if (t == "IDAT" || t == "fdAT") && tags.last() == Some(&t) {
            continue;
        }
        if t == "fcTL" {
            let u = |i: usize| u32::from_be_bytes(data[i..i + 4].try_into().unwrap());
            let s = |i: usize| u16::from_be_bytes(data[i..i + 2].try_into().unwrap());
            fctls.push(format!(
                "seq? {}x{}+{}+{} delay {}/{} dispose {} blend {}",
                u(4),
                u(8),
                u(12),
                u(16),
                s(20),
                s(22),
                data[24],
                data[25]
            ));
        }
        if t == "acTL" {
            tags.push(format!("acTL {:?}", data));
            continue;
        }
        tags.push(t);
    }
    (tags, fctls)
}

fn check_apng(ff: &Path, name: &str, clip: &Clip) {
    let dir = tempfile::tempdir().unwrap();
    let raw = clip.write_raw(dir.path());
    let ref_path = dir.path().join("ref.apng");
    let mut args = clip.input_args(&raw);
    args.extend(["-plays".into(), "0".into(), "-f".into(), "apng".into(), "-y".into()]);
    args.push(ref_path.to_string_lossy().into_owned());
    let t = Instant::now();
    run(ff, &args.iter().map(|s| s.as_str()).collect::<Vec<_>>());
    let t_ff = t.elapsed();
    let reference = std::fs::read(&ref_path).unwrap();

    let t = Instant::now();
    let ours = encode_apng(std::io::Cursor::new(Vec::new()), clip.w, clip.h, Rational::new(1, clip.fps), 1, clip.frames()).unwrap().into_inner();
    let t_ours = t.elapsed();
    eprintln!(
        "apng {name}: {} frames {}x{}, ours {} bytes in {:.3}s, ffmpeg {} bytes in {:.3}s",
        clip.count(),
        clip.w,
        clip.h,
        ours.len(),
        t_ours.as_secs_f64(),
        reference.len(),
        t_ff.as_secs_f64()
    );
    let ours_path = dir.path().join("ours.apng");
    std::fs::write(&ours_path, &ours).unwrap();
    let (to, fo) = apng_summary(&ours);
    let (tr, fr) = apng_summary(&reference);
    let same_choices = fo.iter().zip(fr.iter()).filter(|(a, b)| a == b).count();
    eprintln!("apng {name}: {same_choices}/{} fcTL identical (region, delay, dispose, blend)", fr.len());
    for (i, (a, b)) in fo.iter().zip(fr.iter()).enumerate() {
        if a != b {
            eprintln!("  frame {i}: ours {a} / ffmpeg {b}");
        }
    }
    let delays = |f: &[String]| f.iter().map(|s| s.split(" delay ").nth(1).unwrap().split(' ').next().unwrap().to_string()).collect::<Vec<_>>();
    assert_eq!(delays(&fo), delays(&fr), "apng {name}: delays");
    assert_eq!(to, tr, "apng {name}: chunk structure");
    let (da, db) = (decode_rgba(ff, &ours_path), decode_rgba(ff, &ref_path));
    assert_eq!(da.len(), db.len(), "apng {name}: decoded length");
    assert!(da == db, "apng {name}: decoded frames differ");
}

#[test]
fn apng_matches_ffmpeg_testsrc2() {
    let Some(ff) = ffmpeg() else { return };
    let clip = Clip::new(&ff, "testsrc2=s=160x120:r=10:d=2", 160, 120, 10);
    check_apng(&ff, "testsrc2 160x120", &clip);
}

#[test]
fn apng_matches_ffmpeg_screen_like() {
    let Some(ff) = ffmpeg() else { return };
    let clip = Clip::new(
        &ff,
        "color=white:s=200x150:r=15:d=2[bg];color=red:s=30x20:r=15[fg];[bg][fg]overlay=x='20+t*60':y='50+t*10':shortest=1,format=bgra,geq=r='r(X,Y)':g='g(X,Y)':b='b(X,Y)':a='if(lt(X,20),0,if(lt(Y,10),100,255))'",
        200,
        150,
        15,
    );
    check_apng(&ff, "screen-like with alpha 200x150", &clip);
}

#[test]
fn apng_matches_ffmpeg_odd_size() {
    let Some(ff) = ffmpeg() else { return };
    let clip = Clip::new(&ff, "testsrc=s=173x97:r=12:d=1.5", 173, 97, 12);
    check_apng(&ff, "testsrc 173x97", &clip);
}

#[test]
fn apng_single_frame_is_png() {
    let Some(ff) = ffmpeg() else { return };
    let clip = Clip::new(&ff, "testsrc=s=32x24:r=1:d=1", 32, 24, 1);
    check_apng(&ff, "single 32x24", &clip);
}

#[test]
#[ignore = "timing: cargo test --release -p captare-media --lib gif -- --ignored --nocapture"]
fn apng_speed_800x600() {
    let Some(ff) = ffmpeg() else { return };
    let clip = Clip::new(&ff, "testsrc2=s=800x600:r=25:d=4", 800, 600, 25);
    check_apng(&ff, "testsrc2 800x600", &clip);
}

#[test]
fn av_qsort_sorts() {
    let mut v: Vec<i32> = (0..500).map(|i| i * 7919 % 263).collect();
    super::paletteuse::av_qsort(&mut v, |a, b| (a > b) as i32 - (a < b) as i32);
    assert!(v.windows(2).all(|w| w[0] <= w[1]));
}

#[test]
fn av_reduce_like_ffmpeg() {
    assert_eq!(super::apng::av_reduce(1, 15, 65535), (1, 15, true));
    assert_eq!(super::apng::av_reduce(3003, 90000, 65535), (1001, 30000, true));
    assert_eq!(super::apng::av_reduce(1, 100000, 65535).0, 1);
}

#[test]
#[ignore = "timing breakdown: cargo test --release -p captare-media --lib gif::tests::gif_stage_times -- --ignored --nocapture"]
fn gif_stage_times() {
    let Some(ff) = ffmpeg() else { return };
    let clip = Clip::new(&ff, "testsrc2=s=800x600:r=25:d=4", 800, 600, 25);
    let frames: Vec<VideoFrame> = clip.frames().map(|f| f.unwrap()).collect();
    let t = Instant::now();
    let mut g = PaletteGen::new();
    for f in &frames {
        g.add_frame(f);
    }
    let pal = g.palette().unwrap();
    let t_gen = t.elapsed();
    let t = Instant::now();
    let mut u = PaletteUse::new(pal);
    let idx: Vec<IndexedFrame> = frames.iter().map(|f| u.map(f)).collect();
    let t_use = t.elapsed();
    let t = Instant::now();
    let mut w = GifWriter::new(Vec::new(), 800, 600, *u.palette(), 0).unwrap();
    for (i, f) in idx.iter().enumerate() {
        w.write_frame(f, i as i64, 1, Rational::new(1, 25)).unwrap();
    }
    let out = w.finish().unwrap();
    let t_enc = t.elapsed();
    eprintln!("palettegen {:.3}s ({} colors), paletteuse {:.3}s, encoder+muxer {:.3}s, {} bytes", t_gen.as_secs_f64(), g.color_count(), t_use.as_secs_f64(), t_enc.as_secs_f64(), out.len());
}
