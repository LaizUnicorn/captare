//! MPEG-1 and MPEG-2 pictures out of an MPEG transport or program stream (.ts, .mpg, .vob) or an
//! AVI file. Their containers cut the stream where they like, and give only some of the pictures
//! a time; FFmpeg finds the pictures and works out the other times, and so does this.
//!
//! Rust port of FFmpeg (LGPL-2.1-or-later), see NOTICE: libavcodec/mpegvideo_parser.c and
//! parser.c (the pictures and the times that belong to them), `compute_pkt_fields` of
//! libavformat/demux.c (the times that are missing), `guess_correct_pts` of libavcodec/decode.c
//! and what fftools/ffmpeg_dec.c does with pictures that still have none.

use std::collections::VecDeque;
use std::path::Path;

use anyhow::Result;

use super::es::{Format, Frames};

/// MPEG's clock.
const CLOCK: i64 = 90_000;
/// The most of a stream kept while no picture ends.
const MOST: usize = 64 << 20;

/// When a picture is shown and decoded, and how long it is shown, in 90 kHz ticks.
#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub struct Stamp {
    pub pts: Option<i64>,
    pub dts: Option<i64>,
    pub duration: i64,
}

/// A picture (one field of two belongs to the other) as the parser found it.
pub(super) struct Found {
    data: Vec<u8>,
    pub(super) pts: Option<i64>,
    pub(super) dts: Option<i64>,
    /// 1 I, 2 P, 3 B.
    pub(super) kind: u8,
    /// For how many fields beyond one it is shown.
    repeat: i64,
    rate: (i64, i64),
}

/// What a piece of the stream says of the pictures starting in it, and where it lies.
#[derive(Default, Clone, Copy)]
struct Piece {
    start: i64,
    end: i64,
    pts: Option<i64>,
    dts: Option<i64>,
}

/// `AVCodecParserContext` and `MpvParseContext`.
pub(super) struct Parser {
    buf: Vec<u8>,
    state: u32,
    /// How much of a picture was seen: `frame_start_found`.
    seen: u8,
    at: i64,
    next_frame: i64,
    frame: i64,
    pieces: [Piece; 4],
    piece: usize,
    fetch: bool,
    pts: Option<i64>,
    dts: Option<i64>,
    kind: u8,
    repeat: i64,
    progressive: bool,
}

impl Parser {
    pub(super) fn new() -> Parser {
        // (Pieces are told from none by their places being above 0.)
        let at = 1 << 10;
        Parser { buf: Vec::new(), state: !0, seen: 0, at, next_frame: at, frame: 0, pieces: Default::default(), piece: 0, fetch: true, pts: None, dts: None, kind: 0, repeat: 0, progressive: false }
    }

    /// `ff_fetch_timestamp`
    fn stamp(&mut self, off: i64, remove: bool, fuzzy: bool) {
        if !fuzzy {
            (self.pts, self.dts) = (None, None);
        }
        let at = self.at + off;
        for p in &mut self.pieces {
            if at >= p.start && (self.frame < p.start || (self.frame == 0 && self.next_frame == 0)) && p.end != 0 {
                if !fuzzy || p.dts.is_some() {
                    (self.pts, self.dts) = (p.pts, p.dts);
                }
                if remove {
                    p.start = i64::MAX;
                }
                if at < p.end {
                    break;
                }
            }
        }
    }

    /// `mpeg1_find_frame_end`: where in `b` the picture ends, before it when the start of the
    /// next one began earlier.
    fn end(&mut self, b: &[u8]) -> Option<i64> {
        const EXT: u32 = 0x1B5;
        let mut state = self.state;
        let mut i = 0;
        while i < b.len() {
            if self.seen & 1 == 1 {
                if state == EXT && b[i] & 0xF0 != 0x80 {
                    self.seen -= 1;
                } else if state == EXT + 2 {
                    self.seen = if b[i] & 3 == 3 { 0 } else { (self.seen + 1) & 3 };
                }
                state = state.wrapping_add(1);
            } else {
                // avpriv_find_start_code
                loop {
                    state = state << 8 | b[i] as u32;
                    if state >> 8 == 1 || i + 1 == b.len() {
                        break;
                    }
                    i += 1;
                }
                if self.seen == 0 && (0x101..=0x1AF).contains(&state) {
                    i += 1;
                    self.seen = 4;
                }
                if state == 0x1B7 {
                    (self.seen, self.state) = (0, !0);
                    return Some(i as i64 + 1);
                }
                if self.seen == 2 && state == 0x1B3 {
                    self.seen = 0;
                }
                if self.seen < 4 && state == EXT {
                    self.seen += 1;
                }
                if self.seen == 4 && state >> 8 == 1 && !(0x101..=0x1AF).contains(&state) {
                    (self.seen, self.state) = (0, !0);
                    return Some(i as i64 - 3);
                }
                if self.seen == 0 && state == 0x100 {
                    self.stamp(i as i64 - 3, true, i > 3);
                }
            }
            i += 1;
        }
        self.state = state;
        None
    }

    /// A piece of the stream with its times, or its end: the pictures that end in it.
    pub(super) fn push(&mut self, data: Option<&[u8]>, pts: Option<i64>, dts: Option<i64>, rate: &mut (i64, i64), low_delay: &mut Option<bool>) -> Vec<Found> {
        let mut out = Vec::new();
        let (mut b, ended) = (data.unwrap_or_default(), data.is_none());
        if !b.is_empty() {
            self.piece = (self.piece + 1) & 3;
            self.pieces[self.piece] = Piece { start: self.at, end: self.at + b.len() as i64, pts, dts };
        }
        loop {
            if b.is_empty() && !ended {
                return out;
            }
            if std::mem::take(&mut self.fetch) {
                self.stamp(0, false, false);
            }
            let end = if ended { Some(0) } else { self.end(b) };
            let Some(end) = end else {
                self.buf.extend_from_slice(b);
                self.at += b.len() as i64;
                if self.buf.len() > MOST {
                    self.buf.clear();
                }
                return out;
            };
            self.buf.extend_from_slice(&b[..end.max(0) as usize]);
            let rest = self.buf.split_off((self.buf.len() as i64 + end.min(0)).max(0) as usize);
            let data = std::mem::replace(&mut self.buf, rest);
            // The start of the next picture, that is looked through again.
            self.state = self.buf.iter().fold(self.state, |s, b| s << 8 | *b as u32);
            if !data.is_empty() {
                (self.frame, self.next_frame, self.fetch) = (self.next_frame, self.at + end, true);
                self.headers(&data, rate, low_delay);
                out.push(Found { data, pts: self.pts, dts: self.dts, kind: self.kind, repeat: self.repeat, rate: *rate });
            }
            if ended {
                return out;
            }
            b = &b[end.max(0) as usize..];
            self.at += end.max(0);
        }
    }

    /// `mpegvideo_extract_headers`
    fn headers(&mut self, d: &[u8], rate: &mut (i64, i64), low_delay: &mut Option<bool>) {
        let (mut mpeg2, mut pictures, mut base) = (low_delay.is_some(), 0, (0, 1));
        for (i, w) in d.windows(4).enumerate().filter(|(_, w)| w[..3] == [0, 0, 1]) {
            let b = &d[i + 4..];
            match w[3] {
                0 if b.len() >= 2 => self.kind = b[1] >> 3 & 7,
                0xB3 if b.len() >= 7 => {
                    const RATES: [(i64, i64); 16] = [(0, 0), (24000, 1001), (24, 1), (25, 1), (30000, 1001), (30, 1), (50, 1), (60000, 1001), (60, 1), (15, 1), (5, 1), (10, 1), (12, 1), (15, 1), (0, 0), (0, 0)];
                    base = RATES[b[3] as usize & 15];
                    (*rate, mpeg2) = (base, false);
                }
                0xB5 if !b.is_empty() => match b[0] >> 4 {
                    1 if b.len() >= 6 => {
                        self.progressive = b[1] & 8 != 0;
                        *low_delay = Some(b[5] >> 7 == 1);
                        if base.0 > 0 {
                            *rate = (base.0 * ((b[5] >> 5 & 3) as i64 + 1), base.1 * ((b[5] & 31) as i64 + 1));
                        }
                        mpeg2 = true;
                    }
                    8 if b.len() >= 5 => {
                        let (top_first, again, whole) = (b[3] & 0x80 != 0, b[3] & 2 != 0, b[4] & 0x80 != 0);
                        self.repeat = match (again, self.progressive, whole) {
                            (true, true, _) => if top_first { 5 } else { 3 },
                            (true, false, true) => 2,
                            _ => 1,
                        };
                        pictures += 1;
                    }
                    _ => {}
                },
                1..=0xAF => break,
                _ => {}
            }
        }
        if !mpeg2 || pictures > 1 {
            self.repeat = 1;
        }
    }
}

/// `av_rescale_q`, which rounds to the nearest.
fn rescale(a: i64, num: i128, den: i128) -> i64 {
    let n = a as i128 * num;
    (if n < 0 { (n * 2 - den) / (den * 2) } else { (n * 2 + den) / (den * 2) }) as i64
}

/// The times of a stream's pictures, in the order they are stored in (`FFStream`).
#[derive(Default)]
pub(super) struct Times {
    last_dts: Option<i64>,
    ordered: i64,
    misordered: i64,
    now: Option<i64>,
    last_ip_pts: Option<i64>,
    last_ip_duration: i64,
    earlier: Option<i64>,
}

impl Times {
    /// `compute_pkt_fields`; `delay`: there may be B-pictures. `next` are the times of the piece
    /// in which the picture after `f` begins.
    pub(super) fn fill(&mut self, f: &Found, delay: bool, next: (Option<i64>, Option<i64>)) -> Stamp {
        let (mut pts, mut dts) = (f.pts, f.dts);
        if dts.is_some() {
            if dts == pts && self.last_dts.is_some() {
                if self.last_dts <= dts { self.ordered += 1 } else { self.misordered += 1 }
                if self.ordered + self.misordered > 250 {
                    self.ordered >>= 1;
                    self.misordered >>= 1;
                }
            }
            self.last_dts = dts;
            if self.ordered < 8 * self.misordered && dts == pts {
                dts = None;
            }
        }
        let mut late = delay && f.kind != 3;
        if late && dts == pts {
            dts = None;
        }
        // compute_frame_duration
        let frame = (f.rate.1 * (1 + f.repeat), f.rate.0 * 2);
        let duration = if f.rate.0 > 0 && f.rate.1 * 1000 > f.rate.0 { CLOCK * frame.0 / frame.1 } else { 0 };
        late |= pts.is_some() && dts.is_some() && pts > dts;
        if late {
            dts = dts.or(self.last_ip_pts).or(self.now);
            if self.last_ip_duration == 0 {
                self.last_ip_duration = duration;
            }
            if let Some(d) = dts {
                self.now = Some(d + self.last_ip_duration);
                if pts.is_none() && self.last_ip_duration > 0
                    && let (Some(p), Some(n)) = next
                    && p != n
                    && (d + self.last_ip_duration - n).abs() <= 1
                {
                    pts = Some(n);
                }
            }
            self.last_ip_duration = duration;
            self.last_ip_pts = pts;
        } else if pts.is_some() || dts.is_some() || duration > 0 {
            pts = pts.or(dts).or(self.now);
            dts = pts;
            if let Some(p) = pts {
                self.now = Some(if duration > 0 { after(p, frame) } else { p });
            }
        }
        if pts.is_some() {
            // The earlier of the last two, when B-pictures may come.
            let first = if delay { pts.min(self.earlier) } else { pts };
            self.earlier = if delay { pts.max(self.earlier) } else { self.earlier };
            dts = dts.or(first);
        }
        self.now = self.now.max(dts);
        Stamp { pts, dts, duration }
    }
}

/// `av_add_stable`: `t` and one frame of `frame` seconds, without the rounding adding up.
fn after(t: i64, frame: (i64, i64)) -> i64 {
    let (m, d) = (frame.0 * CLOCK, frame.1);
    if m % d == 0 {
        return t + m / d;
    }
    if m < d {
        return t;
    }
    let (m, d) = (m as i128, d as i128);
    let old = rescale(t, d, m);
    rescale(old + 1, m, d) + t - rescale(old, m, d)
}

/// Which of a picture's two times is right (`guess_correct_pts`), and the last one given.
#[derive(Default)]
struct Guess {
    bad: (i64, i64),
    last: (Option<i64>, Option<i64>),
    shown: Option<(i64, i64)>,
}

pub struct MpegVideo {
    frames: Box<Frames>,
    pub mpeg2: bool,
    /// What an AVI keeps apart of the stream.
    pub header: Vec<u8>,
    /// Pictures a second, by the stream's header.
    pub rate: (i64, i64),
    low_delay: Option<bool>,
    parser: Parser,
    times: Times,
    guess: Guess,
    /// AVI files number their pictures in the order they are stored in: how long one is shown.
    avi: Option<f64>,
    ready: VecDeque<(Vec<u8>, Stamp, u8)>,
    ended: bool,
}

impl MpegVideo {
    /// `None` for other containers and codecs.
    pub fn open(path: &Path) -> Result<Option<MpegVideo>> {
        let (frames, avi, header) = match Frames::open_video(path)? {
            Some(f) => (f, None, Vec::new()),
            None => match Frames::open_avi_video(path)? {
                Some((f, (rate, scale))) => (f, Some(scale as f64 / rate as f64), super::es::video_start(path).map(|v| v.extradata).unwrap_or_default()),
                None => return Ok(None),
            },
        };
        let Format::Video(codec @ ("mpeg1video" | "mpeg2video")) = frames.format else { return Ok(None) };
        let mut v = MpegVideo {
            frames: Box::new(frames),
            mpeg2: codec == "mpeg2video",
            header,
            rate: (0, 1),
            low_delay: None,
            parser: Parser::new(),
            times: Times::default(),
            guess: Guess::default(),
            avi,
            ready: VecDeque::new(),
            ended: false,
        };
        v.fill()?;
        Ok((!v.ready.is_empty()).then_some(v))
    }

    /// Seconds from the start of the file for a picture's time.
    #[cfg(test)]
    pub fn secs_of(&self, ticks: i64) -> f64 {
        self.frames.secs_of(ticks)
    }

    pub fn duration(&self) -> Option<f64> {
        self.frames.duration
    }

    /// Reads on until a picture is ready or the stream ends.
    fn fill(&mut self) -> Result<()> {
        while self.ready.is_empty() && !self.ended {
            let pes = self.frames.pes()?;
            self.ended = pes.is_none();
            let (data, pts, dts) = match &pes {
                Some(p) => (Some(&p.data[..]), p.pts, p.dts),
                None => (None, None, None),
            };
            let found = self.parser.push(data, pts, dts, &mut self.rate, &mut self.low_delay);
            for (i, f) in found.into_iter().enumerate() {
                if self.avi.is_some() {
                    self.ready.push_back((f.data, Stamp { pts: None, dts: f.dts, duration: 0 }, f.kind));
                    continue;
                }
                // (MPEG-1 doesn't say: FFmpeg expects B-pictures.)
                let delay = self.low_delay != Some(true) || f.kind == 3;
                let mut stamp = self.times.fill(&f, delay, if i == 0 { (pts, dts) } else { (None, None) });
                let add = self.frames.added(pes.as_ref().map_or(u64::MAX, |p| p.place), i);
                (stamp.pts, stamp.dts) = (stamp.pts.map(|t| t + add), stamp.dts.map(|t| t + add));
                self.ready.push_back((f.data, stamp, f.kind));
            }
        }
        Ok(())
    }

    /// The next picture as the stream has it, and its times as far as they are known.
    #[allow(clippy::should_implement_trait)] // fallible: not an Iterator
    pub fn next(&mut self) -> Result<Option<(Vec<u8>, Stamp)>> {
        self.fill()?;
        Ok(self.ready.pop_front().map(|(d, s, _)| (d, s)))
    }

    /// When the decoder's picture is shown, in seconds, for the pictures in the order it gives
    /// them: `of` is its own, `by` that of the one it came out with (`None`: at the end), and
    /// `before` that of the one stored before `by`.
    pub fn shown(&mut self, of: Stamp, by: Option<Stamp>, before: Option<Stamp>) -> f64 {
        if let Some(frame) = self.avi {
            // FFmpeg gives it the time it came out at, which is a picture too late.
            let t = match by {
                Some(b) if self.low_delay == Some(true) || before.is_none() => b,
                _ => before.unwrap_or(of),
            };
            return t.dts.unwrap_or(0) as f64 * frame;
        }
        let g = &mut self.guess;
        let (pts, dts) = (of.pts, by.and_then(|b| b.dts));
        if dts.is_some() {
            g.bad.1 += (dts <= g.last.1) as i64;
            g.last.1 = dts;
        } else if pts.is_some() {
            g.last.1 = pts;
        }
        if pts.is_some() {
            g.bad.0 += (pts <= g.last.0) as i64;
            g.last.0 = pts;
        } else if dts.is_some() {
            g.last.0 = dts;
        }
        let best = if (g.bad.0 <= g.bad.1 || dts.is_none()) && pts.is_some() { pts } else { dts };
        let t = best.unwrap_or_else(|| g.shown.map_or(0, |(t, d)| t + d));
        let step = g.shown.map_or(0, |s| t - s.0);
        g.shown = Some((t, if of.duration > 0 { of.duration } else if step > 0 { step } else { g.shown.map_or(1, |s| s.1.max(1)) }));
        self.frames.secs_of(t)
    }

    /// To the last I-picture shown at or before `secs`.
    pub fn seek(&mut self, secs: f64) -> Result<()> {
        // In an AVI the pictures' times are those of other ones, a few away.
        let mut at = secs - self.avi.map_or(0.0, |f| 8.0 * f);
        loop {
            self.go(at)?;
            if at <= 0.0 {
                return Ok(());
            }
            let mut tried = 0;
            while let Some((_, s, kind)) = {
                self.fill()?;
                self.ready.front()
            } {
                if *kind == 1 {
                    let t = s.pts.or(s.dts).filter(|_| self.avi.is_none());
                    if t.is_none_or(|t| self.frames.secs_of(t) <= secs + 1e-6) {
                        return Ok(());
                    }
                    break;
                }
                // None at all: a stream that renews itself bit by bit has none.
                tried += 1;
                if tried > 600 {
                    return self.go(secs);
                }
                self.ready.pop_front();
            }
            at -= 1.0;
        }
    }

    fn go(&mut self, secs: f64) -> Result<()> {
        self.frames.seek(secs.max(0.0))?;
        (self.parser, self.times, self.guess) = (Parser::new(), Times::default(), Guess::default());
        self.ready.clear();
        self.ended = false;
        Ok(())
    }
}
