//! MPEG transport and program streams whose clock starts again in the middle: recordings joined
//! end to end, and DVDs, whose parts each have their own times. FFmpeg goes on from where the
//! part before ended, and so does this: it says how much is added to the times from where on.
//!
//! Rust port of FFmpeg (LGPL-2.1-or-later), see NOTICE: `ts_discontinuity_detect`,
//! `ts_discontinuity_process` and `ist_dts_update` of fftools/ffmpeg_demux.c, and the order in
//! which libavformat/mpegts.c, mpeg.c and the parsers give the packets out, as the pictures and
//! the sound share one correction.

use std::cell::Cell;
use std::collections::VecDeque;
use std::fs::File;
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use anyhow::Result;

use super::es::{CLOCK, WRAP, SoundKind, next_pes, read, video};
use super::mpeg_video::{Parser, Times};
use super::start::{Stamps, pes_dts, pes_header, private_id, ps, ts, ts_layout};

/// What is added to the times, in ticks, from a place in the file on.
type Added<At> = Vec<(At, i64)>;

#[derive(Default, Debug)]
pub struct Restarts {
    /// For the stamps of the pictures, by where their piece stands.
    stamps: Added<u64>,
    /// For the sound, by the piece with the last stamp, and the frame's number since.
    sound: Added<(u64, usize)>,
    /// For MPEG-1 and MPEG-2 pictures, by the piece they came out with, and as which one.
    pictures: Added<(u64, usize)>,
    /// The last times of both, with that added.
    pub last: [Option<i64>; 2],
}

fn added<At: PartialOrd + Copy>(all: &Added<At>, at: At) -> i64 {
    all[..all.partition_point(|a| a.0 <= at)].last().map_or(0, |a| a.1)
}

fn note<At>(all: &mut Added<At>, at: At, add: i64) {
    if all.last().map_or(0, |a| a.1) != add {
        all.push((at, add));
    }
}

impl Restarts {
    /// What is added to the stamp of the piece with pictures at `place`.
    pub fn pictures_at(&self, place: u64) -> i64 {
        added(&self.stamps, place)
    }

    /// What is added to the time of the `n`th frame of sound since the piece at `place` began.
    pub fn sound(&self, place: u64, n: usize) -> i64 {
        added(&self.sound, (place, n))
    }

    /// What is added to the times of the `n`th picture that came out with the piece at `place`.
    pub fn picture(&self, place: u64, n: usize) -> i64 {
        added(&self.pictures, (place, n))
    }
}

/// Files up to this size are looked through; of larger ones, some places first.
const SMALL: u64 = 32 << 20;
const PLACES: u64 = 64;
const PLACE: u64 = 1 << 17;

/// The last file looked at: its sound, its pictures and its length are all asked for.
struct Known {
    path: PathBuf,
    len: u64,
    time: Option<SystemTime>,
    /// The streams that count, and whether all of it was looked through.
    streams: [bool; 2],
    whole: bool,
    found: Option<Arc<Restarts>>,
}
static KNOWN: Mutex<Option<Known>> = Mutex::new(None);

thread_local! {
    /// Whether the pictures and the sound are used.
    static USED: Cell<[bool; 2]> = const { Cell::new([true; 2]) };
}

/// Opens a file of which only the pictures or only the sound is used: the other doesn't count.
pub fn following<T>(streams: [bool; 2], open: impl FnOnce() -> T) -> T {
    struct Back([bool; 2]);
    impl Drop for Back {
        fn drop(&mut self) {
            USED.set(self.0);
        }
    }
    let _back = Back(USED.replace(streams));
    open()
}

/// `None` when the clock of the file runs through, as it nearly always does. `sure`: it is known
/// that it doesn't.
pub fn restarts(path: &Path, sure: bool) -> Option<Arc<Restarts>> {
    let m = std::fs::metadata(path).ok()?;
    let (len, time) = (m.len(), m.modified().ok());
    let streams = USED.get();
    let mut known = KNOWN.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(k) = known.as_ref().filter(|k| k.path == path && k.len == len && k.time == time && k.streams == streams && (k.whole || !sure)) {
        return k.found.clone();
    }
    let look = || -> Result<(bool, Option<Restarts>)> {
        let mut f = BufReader::with_capacity(1 << 16, File::open(path)?);
        let mut head = Vec::new();
        (&mut f).take(1 << 14).read_to_end(&mut head)?;
        let layout = ts_layout(&head);
        if layout.is_none() && !head.starts_with(&[0, 0, 1, 0xBA]) {
            return Ok((true, None));
        }
        if len > SMALL && !sure && !odd(&mut f, len, if layout.is_some() { ts } else { ps })? {
            return Ok((false, None));
        }
        let mut s = Scan { streams, ..Default::default() };
        while !s.run(&mut f, layout)? {}
        Ok((true, (!s.out.stamps.is_empty() || !s.out.sound.is_empty() || !s.out.pictures.is_empty()).then_some(s.out)))
    };
    let (whole, found) = look().unwrap_or_else(|e| {
        log::debug!("{}: {e:#}", path.display());
        (true, None)
    });
    let found = found.map(Arc::new);
    *known = Some(Known { path: path.to_path_buf(), len, time, streams, whole, found: found.clone() });
    found
}

/// Whether the times at places spread over the file look like those of more than one clock.
fn odd(f: &mut BufReader<File>, len: u64, stamps: fn(&[u8]) -> Stamps) -> Result<bool> {
    // Each stream's last time, its first one at the last place and that place, and how many
    // ticks went by for each byte.
    let mut seen: Vec<(u32, i64, i64, u64)> = Vec::new();
    let mut steps = Vec::new();
    // (Never over each other.)
    let place = PLACE.min(len / PLACES / 2);
    for i in 0..PLACES {
        let at = (len - place) / (PLACES - 1) * i;
        f.seek(SeekFrom::Start(at))?;
        let mut b = Vec::new();
        f.take(place).read_to_end(&mut b)?;
        for (id, _, t) in stamps(&b) {
            match seen.iter_mut().find(|s| s.0 == id) {
                None => seen.push((id, t, t, at)),
                Some(s) => {
                    let since = |before: i64| (t - before + WRAP / 2).rem_euclid(WRAP) - WRAP / 2;
                    let step = since(s.1);
                    // (Pictures are not stored in the order they are shown in.)
                    if step < -CLOCK || at == s.3 && step > 10 * CLOCK {
                        return Ok(true);
                    }
                    if at > s.3 {
                        steps.push(since(s.2) as f64 / (at - s.3) as f64);
                        (s.2, s.3) = (t, at);
                    }
                    s.1 = t;
                }
            }
        }
    }
    steps.sort_by(f64::total_cmp);
    let Some(usual) = steps.get(steps.len() / 2).copied() else { return Ok(true) };
    let apart = (len / PLACES) as f64;
    Ok(steps.iter().any(|s| *s * 8.0 < usual && usual * apart > 2.0 * CLOCK as f64 || (*s - usual * 8.0) * apart > 10.0 * CLOCK as f64))
}

/// A piece of a stream that is being put together (`PESContext`).
#[derive(Default)]
struct Piece {
    open: bool,
    place: u64,
    data: Vec<u8>,
    pts: Option<i64>,
    dts: Option<i64>,
    /// How much is still to come, when it says.
    left: Option<usize>,
}

/// `DemuxStream`, in microseconds.
#[derive(Default)]
struct Stream {
    dts: i64,
    next: Option<i64>,
}

#[derive(Default)]
struct Scan {
    out: Restarts,
    /// `ts_offset_discont` and `last_ts`.
    add: i64,
    last: Option<i64>,
    zero: Option<i64>,
    /// Which streams count, and theirs.
    streams: [bool; 2],
    times: [Stream; 2],
    /// Which streams they are; a DVD's sound has a second number.
    ids: [Option<(u16, Option<u8>)>; 2],
    mpeg: Option<Mpeg>,
    finder: Finder,
    /// A picture that comes out when the next one begins: where its stamps stand, and those.
    waiting: Option<Waiting>,
    /// The stamps of a piece no picture began in yet.
    stamps: Option<Waiting>,
    /// How long a picture lasts, how many came since the last decoding time, and that.
    step: f64,
    /// What that seems to be when the stream doesn't say it: each time from one to the next,
    /// and how often it came.
    steps: Vec<(i64, u32)>,
    since: (i64, i64),
    sound: Sound,
}

type Waiting = (u64, i64, i64);

struct Mpeg {
    parser: Parser,
    times: Times,
    rate: (i64, i64),
    low_delay: Option<bool>,
    /// The pieces with stamps whose picture didn't come out yet.
    stamped: VecDeque<Waiting>,
}

/// How much of the sound tells what it is.
const ENOUGH: usize = 1 << 14;

#[derive(Default)]
struct Sound {
    /// Until it is known, all of it so far is in `buf`.
    kind: Option<SoundKind>,
    /// The rate it has, until the first frame with it: those before are what a cut left over.
    rate: Option<u32>,
    buf: Vec<u8>,
    /// Where in `buf` which piece begins, and its time.
    marks: VecDeque<(usize, u64, i64)>,
    /// The time of the next frame, in ticks, and which one it is since the last mark.
    time: Option<f64>,
    began: (u64, usize),
    /// The first frame's time, and how many came since.
    run: Option<(f64, u32)>,
}

/// Where H.264 and H.265 pictures begin (`h264_find_frame_end`).
#[derive(Default)]
struct Finder {
    hevc: bool,
    state: u32,
    /// Whether the picture's first slice was seen, and how many bytes until one says whether it
    /// begins a picture.
    slice: bool,
    soon: u8,
}

impl Finder {
    /// The pictures that begin in `b`, after the stream's first: whether the first bytes of
    /// each are in the piece before.
    fn push(&mut self, b: &[u8]) -> Vec<bool> {
        let mut all = Vec::new();
        for (i, &x) in b.iter().enumerate() {
            if self.soon > 0 {
                self.soon -= 1;
                if self.soon == 0 {
                    // Its first block is the picture's.
                    if x & 0x80 != 0 && self.slice {
                        all.push(i < 4 + self.hevc as usize);
                    }
                    self.slice = true;
                }
            } else if self.state & 0xFF_FFFF == 1 {
                let (slice, before) = if self.hevc {
                    (x >> 1 & 63 < 32, matches!(x >> 1 & 63, 32..=35 | 39))
                } else {
                    (matches!(x & 31, 1 | 2 | 5), matches!(x & 31, 6..=9))
                };
                if slice {
                    self.soon = 1 + self.hevc as u8;
                } else if before && std::mem::take(&mut self.slice) {
                    all.push(i < if self.state == 1 { 4 } else { 3 });
                }
            }
            self.state = self.state << 8 | x as u32;
        }
        all
    }
}

fn ticks_of(micros: i64) -> i64 {
    (micros as f64 * CLOCK as f64 / 1e6).round() as i64
}

fn micros(ticks: i64) -> i64 {
    (ticks as f64 * 1e6 / CLOCK as f64).round() as i64
}

impl Scan {
    /// Looks through the file; false: again, now that the codec is known.
    fn run(&mut self, f: &mut BufReader<File>, layout: Option<(usize, usize)>) -> Result<bool> {
        f.seek(SeekFrom::Start(0))?;
        let Some((size, sync)) = layout else {
            let mut at = 0;
            while let Some(p) = next_pes(f)? {
                let end = f.stream_position()?;
                let place = end - p.len() as u64;
                debug_assert!(place >= at);
                at = end;
                let Some((from, pts)) = pes_header(&p) else { continue };
                let data = p.get(from..).unwrap_or_default();
                let (kind, sub) = match p[3] {
                    0xE0..=0xEF => (0, None),
                    0xC0..=0xDF => (1, None),
                    0xBD if data.starts_with(&[0x0B, 0x77]) => (1, None),
                    0xBD => match private_id(&p) {
                        Some(id @ 0x80..=0x8F) => (1, Some(id)),
                        // (The rest of a frame, when the sound is not a DVD's.)
                        _ if self.ids[1] == Some((0xBD, None)) => (1, None),
                        _ => continue,
                    },
                    _ => continue,
                };
                let id = (p[3] as u16, sub);
                if *self.ids[kind].get_or_insert(id) != id {
                    continue;
                }
                let data = if sub.is_some() { data.get(4..).unwrap_or_default() } else { data };
                if !self.piece(kind, place, data, pts, pes_dts(&p)) {
                    return Ok(false);
                }
            }
            return Ok(self.end());
        };
        let mut pieces = [Piece::default(), Piece::default()];
        let (mut counters, mut lasts) = ([None; 2], [[0u8; 188]; 2]);
        let mut p = [0u8; 192];
        let mut at = 0;
        while read(f, &mut p[..size])? {
            let place = at;
            at += size as u64;
            if p[sync] != 0x47 {
                // Out of step: one byte on, until it fits.
                at = place + 1;
                f.seek(SeekFrom::Start(at))?;
                continue;
            }
            let p = &p[sync..sync + 188];
            if p[3] & 0x10 == 0 {
                continue;
            }
            let (pid, starts) = ((p[1] as u16 & 0x1F) << 8 | p[2] as u16, p[1] & 0x40 != 0);
            let Some(mut data) = p.get(if p[3] & 0x20 != 0 { 5 + p[4] as usize } else { 4 }..) else { continue };
            let kind = match self.ids.iter().position(|i| *i == Some((pid, None))) {
                Some(k) => k,
                None => {
                    let kind = match data {
                        [0, 0, 1, 0xE0..=0xEF, ..] => 0,
                        [0, 0, 1, 0xC0..=0xDF, ..] => 1,
                        [0, 0, 1, 0xBD | 0xFD, ..] if pes_header(data).is_some_and(|h| data.get(h.0..).is_some_and(|d| matches!(d, [0x0B, 0x77, ..] | [0x7F, 0xE0..=0xFF, ..]))) => 1,
                        _ => continue,
                    };
                    if !starts || self.ids[kind].is_some() {
                        continue;
                    }
                    self.ids[kind] = Some((pid, None));
                    kind
                }
            };
            if counters[kind].replace(p[3] & 15) == Some(p[3] & 15) && lasts[kind] == p {
                continue;
            }
            lasts[kind].copy_from_slice(p);
            let s = &mut pieces[kind];
            if starts {
                let done = std::mem::take(s);
                if done.open && !self.deliver(kind, done) {
                    return Ok(false);
                }
                let Some((from, pts)) = pes_header(data).filter(|_| data.starts_with(&[0, 0, 1])) else { continue };
                let left = u16::from_be_bytes([data[4], data[5]]) as usize;
                *s = Piece { open: true, place, data: Vec::new(), pts, dts: pes_dts(data), left: (left > 0).then(|| (left + 6).saturating_sub(from)) };
                data = data.get(from..).unwrap_or_default();
            } else if !s.open {
                continue;
            } else if !s.data.is_empty() && s.data.len() + data.len() > super::es::LONG {
                let part = Piece { open: true, place, left: s.left, ..Default::default() };
                let done = std::mem::replace(s, part);
                if !self.deliver(kind, done) {
                    return Ok(false);
                }
            }
            s.data.extend_from_slice(data);
            if let Some(left) = &mut s.left {
                *left = left.saturating_sub(data.len());
                if *left == 0 {
                    let done = std::mem::take(s);
                    if !self.deliver(kind, done) {
                        return Ok(false);
                    }
                }
            }
        }
        for (kind, s) in pieces.into_iter().enumerate() {
            if s.open && !self.deliver(kind, s) {
                return Ok(false);
            }
        }
        Ok(self.end())
    }

    fn deliver(&mut self, kind: usize, p: Piece) -> bool {
        self.piece(kind, p.place, &p.data, p.pts, p.dts)
    }

    /// A stamp without the clock's starting again every 26 hours, as [`super::es::Frames`] has it.
    fn ticks(&mut self, stamp: Option<i64>) -> Option<i64> {
        let (stamp, early) = (stamp?, 60 * CLOCK);
        let zero = *self.zero.get_or_insert(stamp);
        Some(zero + (stamp - zero + early).rem_euclid(WRAP) - early)
    }

    /// A whole piece of a stream, as the demuxer gives it to the parser.
    fn piece(&mut self, kind: usize, place: u64, data: &[u8], pts: Option<i64>, dts: Option<i64>) -> bool {
        let (pts, dts) = (self.ticks(pts), self.ticks(dts));
        if !self.streams[kind] {
            return true;
        }
        if kind == 1 {
            return self.sound(place, data, pts);
        }
        if self.mpeg.is_none() && matches!(video(data), Some("mpeg1video" | "mpeg2video" | "mpeg4")) {
            *self = Scan { mpeg: Some(Mpeg { parser: Parser::new(video(data) == Some("mpeg4")), times: Times::default(), rate: (0, 1), low_delay: None, stamped: VecDeque::new() }), sound: Sound { kind: self.sound.kind, rate: self.sound.rate, ..Sound::default() }, streams: self.streams, ..Scan::default() };
            return false;
        }
        if self.mpeg.is_some() {
            if let (Some(m), Some(pts), Some(dts)) = (&mut self.mpeg, pts, dts) {
                m.stamped.push_back((place, pts, dts));
            }
            self.mpeg(place, Some(data), pts, dts);
        } else {
            match video(data) {
                Some("hevc") => self.finder.hevc = true,
                Some("h264") if self.step == 0.0 => self.step = crate::colour::h264_rate(data).map_or(0.0, |(n, d)| CLOCK as f64 * d as f64 / n as f64),
                _ => {}
            }
            if let Some(pts) = pts {
                self.stamps = Some((place, pts, dts.unwrap_or(pts)));
            }
            // The stream's first, which nothing comes before.
            if self.since.0 == 0 {
                self.begin();
            }
            for split in self.finder.push(data) {
                let stamps = self.stamps;
                self.picture();
                // One whose first bytes are in the piece before takes this one's time too, but
                // doesn't use it up.
                if split {
                    self.stamps = stamps;
                }
            }
        }
        true
    }

    /// A picture begins, and takes the stamps.
    fn begin(&mut self) {
        self.waiting = self.stamps.take();
        if let Some((.., t)) = self.waiting {
            let step = (t - self.since.1) as f64 / self.since.0 as f64;
            if self.since.0 > 0 && step > 0.0 && step < CLOCK as f64 {
                let step = step.round() as i64;
                match self.steps.iter_mut().find(|s| s.0 == step) {
                    Some(s) => s.1 += 1,
                    None => self.steps.push((step, 1)),
                }
            }
            self.since = (0, t);
        }
        self.since.0 += 1;
    }

    /// The picture that waited comes out, as the next one begins.
    fn picture(&mut self) {
        let of = self.waiting.take();
        self.begin();
        let step = if self.step > 0.0 { self.step } else { self.steps.iter().rev().max_by_key(|s| s.1).map_or(0.0, |s| s.0 as f64) };
        let add = self.packet(0, of.map(|s| s.2), (step * 1e6 / CLOCK as f64) as i64);
        if let Some((place, pts, _)) = of {
            note(&mut self.out.stamps, place, add);
            self.seen(0, pts + add);
        }
    }

    /// Finds the MPEG-1 and MPEG-2 pictures as [`super::mpeg_video::MpegVideo`] does.
    fn mpeg(&mut self, place: u64, data: Option<&[u8]>, pts: Option<i64>, dts: Option<i64>) {
        let Some(m) = &mut self.mpeg else { return };
        let found = m.parser.push(data, pts, dts, &mut m.rate, &mut m.low_delay);
        for (i, f) in found.into_iter().enumerate() {
            let Some(m) = &mut self.mpeg else { return };
            let t = m.times.fill(&f, m.low_delay != Some(true) || f.kind == 3, if i == 0 { (pts, dts) } else { (None, None) });
            let own = m.stamped.iter().position(|s| (Some(s.1), Some(s.2)) == (f.pts, f.dts)).and_then(|n| m.stamped.drain(..=n).next_back());
            let add = self.packet(0, t.dts, micros(t.duration));
            note(&mut self.out.pictures, (place, i), add);
            if let Some((own, ..)) = own {
                note(&mut self.out.stamps, own, add);
            }
            if let Some(t) = t.pts {
                self.seen(0, t + add);
            }
        }
    }

    /// The frames that end in a piece of the sound; false: again, now that it is known what it is.
    fn sound(&mut self, place: u64, data: &[u8], pts: Option<i64>) -> bool {
        let s = &mut self.sound;
        if s.kind.is_none() {
            s.buf.extend_from_slice(data);
            return s.buf.len() < ENOUGH || self.known();
        }
        if let Some(t) = pts {
            s.marks.push_back((s.buf.len(), place, t));
        }
        s.buf.extend_from_slice(data);
        self.frames(false);
        true
    }

    /// Begins anew, knowing what the sound is: a cut one starts in the middle of a frame, where
    /// all kinds of things look like frames of another kind.
    fn known(&mut self) -> bool {
        let (kind, rate) = SoundKind::of(&self.sound.buf);
        let sound = Sound { kind: Some(kind), rate: Some(rate).filter(|r| *r > 0), ..Sound::default() };
        let mpeg = self.mpeg.take().map(|m| Mpeg { parser: Parser::new(m.parser.mpeg4), times: Times::default(), rate: (0, 1), low_delay: None, stamped: VecDeque::new() });
        *self = Scan { mpeg, sound, streams: self.streams, ..Scan::default() };
        false
    }

    fn frames(&mut self, ended: bool) {
        let Some(kind) = self.sound.kind else { return };
        let mut at = 0;
        while let Some(b) = self.sound.buf.get(at..).filter(|b| b.len() >= 7) {
            let Some(f) = kind.frame(b) else {
                at += 1;
                continue;
            };
            // FFmpeg's parser for AC-3 wants to see the next one first.
            if b.len() < f.len + if f.ac3 && !ended { 7 } else { 0 } {
                break;
            }
            let s = &mut self.sound;
            let rate = s.rate.take_if(|r| *r == f.rate).or(s.rate).unwrap_or(f.rate);
            while let Some(m) = s.marks.pop_front_if(|m| m.0 <= at) {
                (s.time, s.began) = (Some(m.2 as f64), (m.1, 0));
            }
            at += f.len;
            // (Part of the frame before.)
            let Some(time) = s.time.filter(|_| !f.dependent) else { continue };
            s.time = Some(time + f.samples as f64 * CLOCK as f64 / rate as f64);
            // Cut in the middle of a frame, there seem to be others in the rest of it, after which
            // the stamps go back to where the frames are.
            let (first, n) = s.run.get_or_insert((time, 0));
            *n += 1;
            let now = micros(time.round() as i64) + self.add;
            if *n < 64 && time > *first && (now..now + 500_000).contains(&self.times[1].dts) {
                self.times[1].dts = now;
            }
            let began = s.began;
            s.began.1 += 1;
            // (FFmpeg doesn't know how long AC-3's are here.)
            let add = self.packet(1, Some(time.round() as i64), if f.ac3 { 0 } else { f.samples as i64 * 1_000_000 / rate as i64 });
            note(&mut self.out.sound, began, add);
            if began.1 == 0 {
                self.seen(1, time.round() as i64 + add);
            }
        }
        let s = &mut self.sound;
        let at = at.min(s.buf.len());
        s.buf.drain(..at);
        s.marks.iter_mut().for_each(|m| m.0 = m.0.saturating_sub(at));
    }

    /// What is added to the times of the packet that comes out now. `lasts` in microseconds.
    fn packet(&mut self, kind: usize, dts: Option<i64>, lasts: i64) -> i64 {
        const FAR: i64 = 10_000_000;
        let s = &mut self.times[kind];
        let add = ticks_of(self.add);
        let Some(dts) = dts else {
            s.dts = s.next.unwrap_or(s.dts);
            s.next = Some(s.dts + lasts);
            return add;
        };
        let now = micros(dts + add);
        let delta = match (s.next, self.last) {
            (Some(next), _) => Some(now - next).filter(|d| d.abs() > FAR || now + 100_000 < s.dts),
            (None, Some(last)) => Some(now - last).filter(|d| d.abs() > FAR),
            _ => None,
        }
        .unwrap_or(0);
        self.add -= delta;
        let add = add - ticks_of(delta);
        s.dts = micros(dts + add);
        s.next = Some(s.dts + lasts);
        self.last = Some(s.dts);
        add
    }

    fn seen(&mut self, kind: usize, t: i64) {
        self.out.last[kind] = self.out.last[kind].max(Some(t));
    }

    /// False: again.
    fn end(&mut self) -> bool {
        if self.sound.kind.is_none() && !self.sound.buf.is_empty() {
            return self.known();
        }
        if self.mpeg.is_some() {
            self.mpeg(u64::MAX, None, None, None);
        }
        self.picture();
        self.frames(true);
        true
    }
}

#[cfg(test)]
#[path = "clock_tests.rs"]
mod tests;
