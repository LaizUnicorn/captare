//! Where the times of an MPEG transport or program stream or an FLV file start, and how long
//! it is. Their times rarely start at 0: FFmpeg takes the earliest stream's start off every
//! time, and the system's readers don't (nor do they agree on where they start).
//!
//! Only the stamps are read, from the start and the end of the file; the pictures and the sound
//! come from the system's reader.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

/// In seconds from the start of the file's earliest stream.
#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub struct Start {
    /// The first picture.
    pub video: Option<f64>,
    /// The first sound.
    pub audio: Option<f64>,
    /// The last picture and the last sound, where their stamps were found.
    pub video_last: Option<f64>,
    pub audio_last: Option<f64>,
}

/// How much is read from the start, at most (FFmpeg's probesize), and from the end.
const HEAD: u64 = 5_000_000;
const TAIL: u64 = 1_000_000;
/// MPEG's clock, and where its 33 bits start again.
const CLOCK: f64 = 90_000.0;
const WRAP: i64 = 1 << 33;

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Kind {
    Video,
    Audio,
}

/// The stamps of one part of the file, in order: each stream's number, kind and time.
pub(super) type Stamps = Vec<(u32, Kind, i64)>;

/// `None` for other containers, and where no stamp was found.
pub fn start(path: &Path) -> Option<Start> {
    let mut f = File::open(path).ok()?;
    let len = f.metadata().ok()?.len();
    let mut part = |at: u64, most: u64| -> Option<Vec<u8>> {
        f.seek(SeekFrom::Start(at)).ok()?;
        let mut b = Vec::new();
        (&mut f).take(most).read_to_end(&mut b).ok()?;
        Some(b)
    };
    let head = part(0, HEAD)?;
    if head.starts_with(b"FLV\x01") {
        return flv(&head);
    }
    let read: fn(&[u8]) -> Stamps = if ts_layout(&head).is_some() {
        ts
    } else if head.starts_with(&[0, 0, 1, 0xBA]) {
        ps
    } else {
        return None;
    };
    let first = read(&head);
    let zero = first.first()?.2;
    // Near the first stamp, also across the clock's wrap.
    let near = |t: i64| zero + ((t - zero + WRAP / 2).rem_euclid(WRAP) - WRAP / 2);
    let mut firsts: Vec<(u32, Kind, i64)> = Vec::new();
    for &(id, kind, t) in &first {
        if !firsts.iter().any(|(i, ..)| *i == id) {
            firsts.push((id, kind, near(t)));
        }
    }
    // MPEG-1 and MPEG-2 pictures before the first stamp are counted back from it.
    #[cfg(feature = "worker")]
    let counted = ts_layout(&head).is_none().then(|| super::mpeg_video::first_shown(&head).map(near)).flatten();
    #[cfg(not(feature = "worker"))]
    let counted = None;
    let base = firsts.iter().map(|f| f.2).chain(counted).min()?;
    let secs = |t: i64| (t - base) as f64 / CLOCK;
    let of = |k: Kind| firsts.iter().find(|f| f.1 == k).map(|f| secs(f.2));
    // After the start, however long: the last stamps, unwrapped once.
    let tail = if len > HEAD { read(&part(len.saturating_sub(TAIL), TAIL)?) } else { first };
    let last = |k: Kind| tail.iter().filter(|s| s.1 == k).map(|s| secs(base + (s.2 - base).rem_euclid(WRAP))).filter(|t| *t < (WRAP - CLOCK as i64 * 60) as f64 / CLOCK).reduce(f64::max);
    let start = Start { video: of(Kind::Video), audio: of(Kind::Audio), video_last: last(Kind::Video), audio_last: last(Kind::Audio) };
    #[cfg(all(any(windows, target_os = "linux"), feature = "worker"))]
    if let Some(r) = super::clock::restarts(path, false) {
        let [video_last, audio_last] = r.last.map(|t| t.map(secs));
        return Some(Start { video_last, audio_last, ..start });
    }
    Some(start)
}

/// Packet size and the offset of the first sync byte: 188 bytes, or 192 with a time before
/// each packet (camcorders' .mts and Blu-ray's .m2ts).
pub(super) fn ts_layout(b: &[u8]) -> Option<(usize, usize)> {
    [(188, 0), (192, 4)].into_iter().find(|(size, at)| (0..5).all(|i| b.get(at + i * size) == Some(&0x47)))
}

pub(super) fn ts(b: &[u8]) -> Stamps {
    // A part from the middle of the file starts inside a packet.
    let Some((size, at)) = (0..192).find_map(|i| ts_layout(b.get(i..)?).map(|(s, a)| (s, i + a))) else { return Vec::new() };
    let (mut out, mut unsure) = (Vec::new(), Vec::new());
    for p in b[at..].chunks_exact(size).chain(Some(&b[at + (b.len() - at) / size * size..])) {
        // A packet that starts a PES packet, with a payload.
        if p.len() < 188 || p[0] != 0x47 || p[1] & 0x40 == 0 || p[3] & 0x10 == 0 {
            continue;
        }
        let payload = if p[3] & 0x20 != 0 { 5 + p[4] as usize } else { 4 };
        let (pid, d) = ((p[1] as u32 & 0x1F) << 8 | p[2] as u32, p[..188].get(payload..).unwrap_or_default());
        // (The numbers of a DVD's streams mean nothing here: such data is of a kind nobody knows.)
        let dvd = d.starts_with(&[0, 0, 1, 0xBD]) && private_id(d).is_some_and(|n| matches!(n, 0x80..=0x8F | 0xA0..=0xBF));
        if let Some((kind, t)) = pes(d).filter(|_| !dvd) {
            out.push((pid, kind, t));
        } else if d.starts_with(&[0, 0, 1, 0xBD])
            && let Some((_, Some(t))) = pes_header(d)
        {
            unsure.push((out.len(), pid, t));
        }
    }
    // Private sound cut in the middle of a frame: what follows in the stream says what it is.
    for (at, pid, t) in unsure.into_iter().rev() {
        if out.iter().any(|o| o.0 == pid && o.1 == Kind::Audio) {
            out.insert(at, (pid, Kind::Audio, t));
        }
    }
    out
}

pub(super) fn ps(b: &[u8]) -> Stamps {
    let mut out = Vec::new();
    let mut i = 0;
    while let Some(n) = b.get(i..).and_then(|b| b.windows(3).position(|w| w == [0, 0, 1])) {
        i += n;
        let Some(&id) = b.get(i + 3) else { break };
        match id {
            0xBD | 0xC0..=0xEF => {
                if let Some((kind, t)) = pes(&b[i..]) {
                    // DVDs keep their streams apart in the private stream's first byte.
                    let sub = if id == 0xBD { private_id(&b[i..]).unwrap_or(0) as u32 } else { 0 };
                    out.push(((id as u32) << 8 | sub, kind, t));
                }
                let len = b.get(i + 4..i + 6).map_or(0, |l| u16::from_be_bytes([l[0], l[1]]) as usize);
                i += 6 + len;
            }
            _ => i += 4,
        }
    }
    out
}

/// When the picture or sound in a PES packet is decoded: not said when it is shown then too.
#[cfg(feature = "worker")]
pub(super) fn pes_dts(b: &[u8]) -> Option<i64> {
    let (at, pts) = pes_header(b)?;
    let mpeg2 = b[6] & 0xC0 == 0x80;
    let s = if mpeg2 && b[7] & 0xC0 == 0xC0 {
        b.get(14..19)?
    } else if !mpeg2 && b[at.checked_sub(10)?] & 0xF0 == 0x30 {
        b.get(at - 5..at)?
    } else {
        return pts;
    };
    Some((s[0] as i64 >> 1 & 7) << 30 | (s[1] as i64) << 22 | (s[2] as i64 >> 1) << 15 | (s[3] as i64) << 7 | s[4] as i64 >> 1)
}

/// Where a PES packet's data starts and its presentation time.
pub(super) fn pes_header(b: &[u8]) -> Option<(usize, Option<i64>)> {
    let stamp = |at: usize| -> Option<i64> {
        let s = b.get(at..at + 5)?;
        Some((s[0] as i64 >> 1 & 7) << 30 | (s[1] as i64) << 22 | (s[2] as i64 >> 1) << 15 | (s[3] as i64) << 7 | s[4] as i64 >> 1)
    };
    let mut at = 6;
    if b.get(at)? & 0xC0 == 0x80 {
        // MPEG-2
        let has = b.get(7)? & 0x80 != 0;
        return Some((9 + *b.get(8)? as usize, if has { Some(stamp(9)?) } else { None }));
    }
    // MPEG-1: stuffing, a buffer size, then the stamps.
    while *b.get(at)? == 0xFF && at < 6 + 16 {
        at += 1;
    }
    if b.get(at)? & 0xC0 == 0x40 {
        at += 2;
    }
    Some(match b.get(at)? & 0xF0 {
        0x20 => (at + 5, Some(stamp(at)?)),
        0x30 => (at + 10, Some(stamp(at)?)),
        _ => (at + 1, None),
    })
}

pub(super) fn private_id(b: &[u8]) -> Option<u8> {
    b.get(pes_header(b)?.0).copied()
}

/// The kind and time of a PES packet that says its time.
fn pes(b: &[u8]) -> Option<(Kind, i64)> {
    if !b.starts_with(&[0, 0, 1]) {
        return None;
    }
    let (data, t) = pes_header(b)?;
    let kind = match *b.get(3)? {
        0xE0..=0xEF => Kind::Video,
        0xC0..=0xDF => Kind::Audio,
        // Private streams: AC-3, DTS or a DVD's sound, not subtitles.
        0xBD | 0xFD => match b.get(data..data + 2) {
            Some([0x0B, 0x77] | [0x7F, 0xFE] | [0x80..=0x8F | 0xA0..=0xBF, _]) => Kind::Audio,
            // Opus
            Some([0x7F, 0xE0..=0xFF]) => Kind::Audio,
            // VC-1 and others in an extended stream
            Some([0, 0]) if b[3] == 0xFD => Kind::Video,
            _ => return None,
        },
        _ => return None,
    };
    Some((kind, t?))
}

fn flv(b: &[u8]) -> Option<Start> {
    let (mut video, mut audio) = (None, None);
    let mut i = u32::from_be_bytes(b.get(5..9)?.try_into().ok()?) as usize + 4;
    while let Some(h) = b.get(i..i.checked_add(11)?) {
        let size = u32::from_be_bytes([0, h[1], h[2], h[3]]) as usize;
        let ms = i32::from_be_bytes([h[7], h[4], h[5], h[6]]) as i64;
        let Some(d) = b.get(i + 11..i + 11 + size) else { break };
        match (h[0] & 0x1F, d) {
            // H.264: after the decoder's setup, with the picture's delay.
            (9, [f, kind, c0, c1, c2, ..]) if f & 0x0F == 7 => {
                if *kind == 1 {
                    let delay = (u32::from_be_bytes([0, *c0, *c1, *c2]) << 8) as i32 >> 8;
                    video.get_or_insert(ms + delay as i64);
                }
            }
            (9, [_, _, ..]) => {
                video.get_or_insert(ms);
            }
            // AAC, and what has its codec's name in letters: after the decoder's setup.
            (8, [f, 0, ..]) if f >> 4 == 10 => {}
            (8, [f, _, ..]) if f >> 4 == 9 && f & 15 != 1 => {}
            (8, [_, _, ..]) => {
                audio.get_or_insert(ms);
            }
            _ => {}
        }
        if video.is_some() && audio.is_some() {
            break;
        }
        i += 11 + size + 4;
    }
    let base = [video, audio].into_iter().flatten().min()?;
    let secs = |t: Option<i64>| t.map(|t| (t - base) as f64 / 1000.0);
    Some(Start { video: secs(video), audio: secs(audio), video_last: None, audio_last: None })
}

/// How much earlier than asked to look for a picture, one after the other: the systems' readers
/// land by the file's bit rate in these containers, often too late, and spoil the first
/// pictures after landing. The last try reads from the start of the file.
pub const EARLIER: [f64; 5] = [1.0, 4.0, 15.0, 60.0, f64::INFINITY];

#[cfg(test)]
mod tests {
    use super::*;
    use crate::filter::reftool::ffmpeg;

    /// FFmpeg's start of each stream and its end, for every container read here.
    #[test]
    fn starts_are_ffmpegs() {
        let Some(ff) = ffmpeg() else { return };
        for (name, codecs) in [
            ("a.ts", ["-c:v", "libx264", "-c:a", "aac"]),
            ("b.ts", ["-c:v", "mpeg2video", "-c:a", "ac3"]),
            ("c.m2ts", ["-c:v", "libx264", "-c:a", "ac3"]),
            ("d.mpg", ["-c:v", "mpeg1video", "-c:a", "mp2"]),
            ("e.vob", ["-c:v", "mpeg2video", "-c:a", "ac3"]),
            ("f.flv", ["-c:v", "libx264", "-c:a", "aac"]),
        ] {
            let f = ff.path(name);
            let mut a = vec!["-v", "error", "-f", "lavfi", "-i", "testsrc2=size=320x180:rate=25:duration=9", "-f", "lavfi", "-i", "sine=duration=9:sample_rate=48000", "-pix_fmt", "yuv420p"];
            a.extend(codecs);
            a.push(&f);
            ff.run(&a);
            let s = start(Path::new(&f)).unwrap();
            let text = ff.run(&["-v", "error", "-i", &f, "-map", "0", "-c", "copy", "-f", "framecrc", "-"]);
            let text = String::from_utf8(text).unwrap();
            let tb = if name == "f.flv" { 1000.0 } else { 90_000.0 };
            for (i, first, last) in [("0,", s.video, s.video_last), ("1,", s.audio, s.audio_last)] {
                let times: Vec<f64> = text.lines().filter(|l| l.starts_with(i)).map(|l| l.split(',').nth(2).unwrap().trim().parse::<f64>().unwrap() / tb).filter(|t| *t > -1e6).collect();
                let want = times.iter().copied().reduce(f64::min).unwrap();
                assert!((first.unwrap() - want).abs() < 2e-3, "{name} stream {i} {first:?}, FFmpeg {want}");
                if name != "f.flv" {
                    // Sound packets hold several frames under one stamp.
                    let want = times.iter().copied().reduce(f64::max).unwrap();
                    assert!((last.unwrap() - want).abs() < 0.35, "{name} stream {i} ends {last:?}, FFmpeg {want}");
                }
            }
        }
    }

    /// Anything else, cut anywhere, is refused or read without a panic.
    #[test]
    fn cut_and_broken_files_are_harmless() {
        let pes = [0u8, 0, 1, 0xE0, 0, 0, 0x80, 0x80, 5, 0x21, 0, 1, 0, 1, 0, 0];
        let mut ts_file = Vec::new();
        for i in 0..20u8 {
            let mut p = vec![0x47, 0x41, 0, 0x10 | i & 15];
            p.extend(pes);
            p.resize(188, 0xFF);
            ts_file.extend(p);
        }
        let mut ps_file = vec![0, 0, 1, 0xBA];
        ps_file.extend(pes);
        ps_file.extend([0, 0, 1, 0xBD, 0, 3, 0x81, 0x80, 0]);
        let mut flv_file = b"FLV\x01\x05\0\0\0\x09\0\0\0\0\x09\0\0\x06\0\0\x28\0\0\0\0".to_vec();
        flv_file.extend([0x17, 1, 0, 0, 80, 0]);
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("x");
        let mut seed = 7u32;
        for file in [ts_file, ps_file, flv_file] {
            std::fs::write(&f, &file).unwrap();
            assert!(start(&f).is_some());
            for n in 0..400 {
                let mut b = file.clone();
                b.truncate(b.len() * (n % 40 + 1) / 40);
                for _ in 0..n % 7 {
                    seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                    let at = (seed >> 8) as usize % b.len().max(1);
                    if at > 4 && at < b.len() {
                        b[at] = seed as u8;
                    }
                }
                std::fs::write(&f, &b).unwrap();
                let _ = start(&f);
            }
        }
    }
}
