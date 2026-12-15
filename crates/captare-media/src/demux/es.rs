//! The compressed sound of containers the other demuxers don't read (MPEG transport and program
//! streams, FLV, AVI) and of bare .aac and .ac3 files, frame by frame, and the pictures of the
//! MPEG streams. For Captare's own decoders, as the systems lack some of those formats and
//! change others on the way, and for GStreamer's, whose own demuxers get the times after a seek
//! wrong in MPEG streams.

use std::collections::VecDeque;
use std::fs::File;
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::path::Path;

use anyhow::{Result, anyhow};

use super::start::{pes_header, private_id, ts_layout};

/// What the frames are.
#[derive(Debug, Clone, PartialEq)]
pub enum Format {
    /// AAC, without the ADTS headers; the AudioSpecificConfig.
    Aac(Vec<u8>),
    /// AC-3 and E-AC-3, with their headers.
    Ac3,
    /// MPEG audio (MP2, MP3) of this layer, as it is cut in the container.
    Mpeg(u8),
    /// Pictures: FFmpeg's name for the codec.
    Video(&'static str),
}

#[derive(Clone, Copy)]
enum Container {
    /// Packet size, where its sync byte is, the stream's number and the last packet's counter.
    Ts { size: usize, sync: usize, pid: u16, counter: Option<u8> },
    /// The stream's number, and in the private stream the number in front of its data.
    Ps { id: u8, sub: Option<u8> },
    Flv,
    Avi { stream: [u8; 2] },
    Bare,
}

/// How the frames stand in the data.
#[derive(Clone, Copy, PartialEq)]
enum Framing {
    Adts,
    Ac3,
    /// Each piece of data is a frame.
    Pieces,
    /// What starts with one stamp and ends before the next: a picture or more.
    Stamped,
}

pub struct Frames {
    f: BufReader<File>,
    len: u64,
    container: Container,
    framing: Framing,
    pub format: Format,
    /// Seconds, where the container says.
    pub duration: Option<f64>,
    /// Data not given out yet, and where in it which time (in seconds) applies from.
    buf: Vec<u8>,
    marks: VecDeque<(usize, f64)>,
    /// For pictures, where in the file the pieces that begin in `buf` stand.
    places: VecDeque<u64>,
    /// The time of the next frame, unless a mark says otherwise.
    time: f64,
    /// Whether a packet that starts a frame's data was seen since the last seek.
    started: bool,
    /// The stream's first stamp, once seen, and the seconds it stands for.
    zero: (Option<i64>, f64),
    /// Read while seeking.
    held: Option<(Vec<u8>, f64)>,
}

/// The largest piece of sound data taken from a container, and how much of a file is looked
/// through for its sound (FFmpeg's probesize).
const MOST: usize = 1 << 20;
const PROBE: u64 = 5_000_000;
/// MPEG's clock, and where its 33 bits start again.
const CLOCK: i64 = 90_000;
const WRAP: i64 = 1 << 33;

/// An ADTS header: its length, the frame's, the AudioSpecificConfig and the sample rate.
fn adts(b: &[u8]) -> Option<(usize, usize, [u8; 2], u32)> {
    let h = b.get(..7)?;
    if h[0] != 0xFF || h[1] & 0xF6 != 0xF0 {
        return None;
    }
    let index = h[2] >> 2 & 15;
    let rate = *[96000u32, 88200, 64000, 48000, 44100, 32000, 24000, 22050, 16000, 12000, 11025, 8000, 7350].get(index as usize)?;
    let head = if h[1] & 1 == 1 { 7 } else { 9 };
    let len = (h[3] as usize & 3) << 11 | (h[4] as usize) << 3 | (h[5] as usize) >> 5;
    let (object, channels) = ((h[2] >> 6) + 1, (h[2] & 1) << 2 | h[3] >> 6);
    let asc = (object as u16) << 11 | (index as u16) << 7 | (channels as u16) << 3;
    (len > head).then_some((head, len, asc.to_be_bytes(), rate))
}

/// An AC-3 or E-AC-3 frame's length, its samples, rate, and whether it belongs to the frame
/// before it (E-AC-3's dependent substreams).
fn ac3(b: &[u8]) -> Option<(usize, u32, u32, bool)> {
    if !b.starts_with(&[0x0B, 0x77]) {
        return None;
    }
    let bsid = b.get(5)? >> 3;
    let rates = [48000u32, 44100, 32000];
    if bsid <= 10 {
        let (rate, code) = (*rates.get((b[4] >> 6) as usize)?, (b[4] & 0x3F) as usize);
        let kbps = *[32usize, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 384, 448, 512, 576, 640].get(code >> 1)?;
        let words = match rate {
            48000 => kbps * 2,
            44100 => kbps * 1000 * 1536 / 44100 / 16 + (code & 1),
            _ => kbps * 3,
        };
        return Some((words * 2, 1536, rate >> bsid.saturating_sub(8), false));
    }
    if bsid > 16 {
        return None;
    }
    let len = ((b[2] as usize & 7) << 8 | b[3] as usize) * 2 + 2;
    let (rate, blocks) = match b[4] >> 6 {
        3 => (rates.get((b[4] >> 4 & 3) as usize)? / 2, 6),
        r => (rates[r as usize], [1, 2, 3, 6][(b[4] >> 4 & 3) as usize]),
    };
    (len >= 7).then_some((len, blocks * 256, rate, b[2] >> 6 == 1))
}

/// FFmpeg's name for the codec of a piece of video that starts with a key frame, `None` when
/// it doesn't.
fn video(b: &[u8]) -> Option<&'static str> {
    let mut codes = b.windows(5).filter(|w| w[..3] == [0, 0, 1]);
    codes.clone().find_map(|w| match (w[3], w[4]) {
        (0xB3, _) => Some(if codes.any(|w| w[3] == 0xB5) { "mpeg2video" } else { "mpeg1video" }),
        // Parameter sets. (MPEG-2's slices have codes like H.264's, but come after 0 or B3.)
        (0x27 | 0x47 | 0x67, _) => Some("h264"),
        (0x40 | 0x42, 1) => Some("hevc"),
        (0, _) => Some(""),
        _ => None,
    }).filter(|c| !c.is_empty())
}

impl Frames {
    /// The first pictures of an MPEG transport or program stream, `None` for other files and
    /// codecs.
    pub fn open_video(path: &Path) -> Result<Option<Frames>> {
        let f = File::open(path)?;
        let len = f.metadata()?.len();
        let mut f = BufReader::with_capacity(1 << 16, f);
        let mut head = Vec::new();
        (&mut f).take(1 << 14).read_to_end(&mut head)?;
        f.seek(SeekFrom::Start(0))?;
        let mut container = if let Some((size, sync)) = ts_layout(&head) {
            let mut p = [0u8; 192];
            let mut at = 0;
            loop {
                if at >= PROBE || !read(&mut f, &mut p[..size])? {
                    return Ok(None);
                }
                at += size as u64;
                let p = &p[sync..sync + 188];
                let from = if p[3] & 0x20 != 0 { 5 + p[4] as usize } else { 4 };
                if p[0] == 0x47 && p[1] & 0x40 != 0 && p[3] & 0x10 != 0 && matches!(p.get(from..), Some([0, 0, 1, 0xE0..=0xEF, ..])) {
                    break Container::Ts { size, sync, pid: (p[1] as u16 & 0x1F) << 8 | p[2] as u16, counter: None };
                }
            }
        } else if head.starts_with(&[0, 0, 1, 0xBA]) {
            loop {
                match next_pes(&mut f)? {
                    Some(p) if p[3] >= 0xE0 => break Container::Ps { id: p[3], sub: None },
                    Some(_) if f.stream_position()? < PROBE => {}
                    _ => return Ok(None),
                }
            }
        } else {
            return Ok(None);
        };
        if let Container::Ts { counter, .. } = &mut container {
            *counter = None;
        }
        let Some(s) = super::start::start(path) else { return Ok(None) };
        let Some(v) = s.video else { return Ok(None) };
        let duration = s.video_last.into_iter().chain(s.audio_last).reduce(f64::max);
        let mut s = Frames { f, len, container, framing: Framing::Stamped, format: Format::Video(""), duration, buf: Vec::new(), marks: VecDeque::new(), places: VecDeque::new(), time: 0.0, started: false, zero: (None, v), held: None };
        s.rewind()?;
        while let Some((b, _)) = s.next()? {
            if let Some(codec) = video(&b) {
                s.format = Format::Video(codec);
                s.rewind()?;
                return Ok(Some(s));
            }
            if s.f.stream_position()? > PROBE {
                break;
            }
        }
        Ok(None)
    }

    /// The first sound, `None` for other files and other sound.
    pub fn open(path: &Path) -> Result<Option<Frames>> {
        let f = File::open(path)?;
        let len = f.metadata()?.len();
        let mut f = BufReader::with_capacity(1 << 16, f);
        let mut head = Vec::new();
        (&mut f).take(1 << 14).read_to_end(&mut head)?;
        let (mut duration, mut format) = (None, Format::Ac3);
        let (container, framing) = if let Some((size, sync)) = ts_layout(&head) {
            let Some((pid, framing, found)) = find_ts(&mut f, size, sync)? else { return Ok(None) };
            format = found;
            (Container::Ts { size, sync, pid, counter: None }, framing)
        } else if head.starts_with(&[0, 0, 1, 0xBA]) {
            let Some((id, sub, found)) = find_ps(&mut f)? else { return Ok(None) };
            let framing = if found == Format::Ac3 { Framing::Ac3 } else { Framing::Stamped };
            format = found;
            (Container::Ps { id, sub }, framing)
        } else if head.starts_with(b"FLV\x01") {
            (Container::Flv, Framing::Pieces)
        } else if head.starts_with(b"RIFF") && head.get(8..12) == Some(b"AVI ") {
            let Some((stream, secs)) = find_avi(&mut f)? else { return Ok(None) };
            duration = secs;
            (Container::Avi { stream }, Framing::Ac3)
        } else if let Some((n, samples, rate, _)) = ac3(&head)
            && head.get(n..).is_some_and(|b| b.is_empty() || ac3(b).is_some())
        {
            duration = Some(len as f64 / n as f64 * samples as f64 / rate as f64);
            (Container::Bare, Framing::Ac3)
        } else if let Some((_, n, ..)) = adts(&head)
            && head.get(n..).is_some_and(|b| b.is_empty() || adts(b).is_some())
        {
            (Container::Bare, Framing::Adts)
        } else {
            return Ok(None);
        };
        let mut zero = (None, 0.0);
        if !matches!(container, Container::Avi { .. } | Container::Bare) {
            let Some(s) = super::start::start(path) else { return Ok(None) };
            let Some(a) = s.audio else { return Ok(None) };
            zero.1 = a;
            duration = s.video_last.into_iter().chain(s.audio_last).reduce(f64::max);
        }
        let mut s = Frames { f, len, container, framing, format, duration, buf: Vec::new(), marks: VecDeque::new(), places: VecDeque::new(), time: 0.0, started: false, zero, held: None };
        s.rewind()?;
        match framing {
            Framing::Ac3 | Framing::Stamped => {}
            Framing::Adts => {
                // The configuration is in every header, but for unusual channels (0), which
                // only the stream describes.
                let asc = loop {
                    if let Some(h) = (0..s.buf.len()).find_map(|i| adts(&s.buf[i..]).filter(|h| s.buf.get(i + h.1..).is_some_and(|b| b.is_empty() || adts(b).is_some()))) {
                        break h.2;
                    }
                    if s.buf.len() > MOST || !s.fill()? {
                        return Ok(None);
                    }
                };
                if asc[1] >> 3 & 15 == 0 {
                    return Ok(None);
                }
                s.format = Format::Aac(asc.to_vec());
            }
            // Finds the configuration on the way.
            Framing::Pieces => {
                if !s.fill()? {
                    return Ok(None);
                }
            }
        }
        s.rewind()?;
        Ok(Some(s))
    }

    /// To the first frame.
    fn rewind(&mut self) -> Result<()> {
        let mut at = 0;
        if let Container::Flv = self.container {
            let mut h = [0; 9];
            self.f.seek(SeekFrom::Start(0))?;
            self.f.read_exact(&mut h)?;
            at = u32::from_be_bytes([h[5], h[6], h[7], h[8]]) as u64 + 4;
        }
        self.go(at)?;
        self.time = self.zero.1;
        Ok(())
    }

    fn go(&mut self, at: u64) -> Result<()> {
        self.f.seek(SeekFrom::Start(at))?;
        self.buf.clear();
        self.marks.clear();
        self.places.clear();
        self.held = None;
        self.started = false;
        if let Container::Ts { counter, .. } = &mut self.container {
            *counter = None;
        }
        Ok(())
    }

    /// What is read next, from `size` bytes before here in the file, plays from the 90 kHz
    /// time `stamp`.
    fn mark(&mut self, stamp: Option<i64>, size: usize) -> Result<()> {
        let Some(stamp) = stamp else { return Ok(()) };
        self.places.push_back(self.f.stream_position()? - size as u64);
        let zero = *self.zero.0.get_or_insert(stamp);
        // A minute before the first stamp is still before it.
        let early = 60 * CLOCK;
        let secs = ((stamp - zero + early).rem_euclid(WRAP) - early) as f64 / CLOCK as f64;
        self.marks.push_back((self.buf.len(), self.zero.1 + secs));
        Ok(())
    }

    /// Reads up to the next piece of the stream's data; false at the end.
    fn fill(&mut self) -> Result<bool> {
        loop {
            match self.container {
                Container::Ts { size, sync, pid, counter } => {
                    let mut p = [0u8; 192];
                    if !read(&mut self.f, &mut p[..size])? {
                        return Ok(false);
                    }
                    if p[sync] != 0x47 {
                        if !self.step_in(size, sync)? {
                            return Ok(false);
                        }
                        continue;
                    }
                    let p = &p[sync..sync + 188];
                    if (p[1] as u16 & 0x1F) << 8 | p[2] as u16 != pid || p[3] & 0x10 == 0 {
                        continue;
                    }
                    // A packet sent twice.
                    let c = p[3] & 15;
                    if counter == Some(c) {
                        continue;
                    }
                    self.container = Container::Ts { size, sync, pid, counter: Some(c) };
                    let from = if p[3] & 0x20 != 0 { 5 + p[4] as usize } else { 4 };
                    let Some(data) = p.get(from..) else { continue };
                    if p[1] & 0x40 == 0 {
                        if !self.started {
                            continue;
                        }
                        self.buf.extend_from_slice(data);
                        return Ok(true);
                    }
                    let Some((at, stamp)) = pes_header(data).filter(|_| data.starts_with(&[0, 0, 1])) else { continue };
                    self.started = true;
                    self.mark(stamp, size)?;
                    self.buf.extend_from_slice(data.get(at..).unwrap_or_default());
                    return Ok(true);
                }
                Container::Ps { id, sub } => {
                    let Some(pes) = next_pes(&mut self.f)? else { return Ok(false) };
                    if pes[3] != id {
                        continue;
                    }
                    let Some((mut at, stamp)) = pes_header(&pes) else { continue };
                    if let Some(sub) = sub {
                        if pes.get(at) != Some(&sub) {
                            continue;
                        }
                        // The number, how many frames start here and where the first does.
                        at += 4;
                    }
                    self.mark(stamp, pes.len())?;
                    self.buf.extend_from_slice(pes.get(at..).unwrap_or_default());
                    return Ok(true);
                }
                Container::Flv => {
                    let mut h = [0u8; 11];
                    if !read(&mut self.f, &mut h)? {
                        return Ok(false);
                    }
                    let size = u32::from_be_bytes([0, h[1], h[2], h[3]]) as usize;
                    let ms = i32::from_be_bytes([h[7], h[4], h[5], h[6]]) as i64;
                    if h[0] & 0x1F != 8 || !(3..=MOST).contains(&size) {
                        self.f.seek_relative(size as i64 + 4)?;
                        continue;
                    }
                    let mut d = vec![0; size + 4];
                    if !read(&mut self.f, &mut d)? {
                        return Ok(false);
                    }
                    d.truncate(size);
                    if d[0] >> 4 != 10 {
                        // Another format (MP3 and others): the system's.
                        return Ok(false);
                    }
                    if d[1] == 0 {
                        self.format = Format::Aac(d[2..].to_vec());
                        continue;
                    }
                    if !matches!(self.format, Format::Aac(_)) {
                        continue;
                    }
                    let zero = *self.zero.0.get_or_insert(ms);
                    self.marks.push_back((self.buf.len(), self.zero.1 + (ms - zero) as f64 / 1000.0));
                    self.buf.extend_from_slice(&d[2..]);
                    return Ok(true);
                }
                Container::Avi { stream } => {
                    let mut h = [0u8; 8];
                    if !read(&mut self.f, &mut h)? {
                        return Ok(false);
                    }
                    let size = u32::from_le_bytes([h[4], h[5], h[6], h[7]]) as usize;
                    let padded = size as i64 + (size & 1) as i64;
                    if matches!(&h[..4], b"RIFF" | b"LIST") {
                        let mut kind = [0; 4];
                        if !read(&mut self.f, &mut kind)? {
                            return Ok(false);
                        }
                        if !matches!(&kind, b"AVI " | b"AVIX" | b"movi" | b"rec ") {
                            self.f.seek_relative((padded - 4).max(0))?;
                        }
                        continue;
                    }
                    if h[..2] != stream || &h[2..4] != b"wb" || size > MOST {
                        self.f.seek_relative(padded)?;
                        continue;
                    }
                    let at = self.buf.len();
                    self.buf.resize(at + size, 0);
                    if !read(&mut self.f, &mut self.buf[at..])? {
                        self.buf.truncate(at);
                        return Ok(false);
                    }
                    self.f.seek_relative((size & 1) as i64)?;
                    return Ok(true);
                }
                Container::Bare => {
                    let n = (&mut self.f).take(1 << 14).read_to_end(&mut self.buf)?;
                    return Ok(n > 0);
                }
            }
        }
    }

    /// A transport stream out of step: on to the next place with two sync bytes a packet
    /// apart. False when there is none.
    fn step_in(&mut self, size: usize, sync: usize) -> Result<bool> {
        let mut at = self.f.stream_position()? - size as u64 + 1;
        loop {
            self.f.seek(SeekFrom::Start(at))?;
            let mut b = Vec::new();
            (&mut self.f).take(1 << 14).read_to_end(&mut b)?;
            let last = b.len().saturating_sub(sync + size);
            if last == 0 {
                return Ok(false);
            }
            if let Some(n) = (0..last).find(|i| b[i + sync] == 0x47 && b[i + sync + size] == 0x47) {
                self.f.seek(SeekFrom::Start(at + n as u64))?;
                return Ok(true);
            }
            at += last as u64;
        }
    }

    /// The next frame and its time, `None` at the end.
    #[allow(clippy::should_implement_trait)] // fallible: not an Iterator
    pub fn next(&mut self) -> Result<Option<(Vec<u8>, f64)>> {
        if let Some(f) = self.held.take() {
            return Ok(Some(f));
        }
        let mut ended = false;
        // How much at the front belongs to no frame.
        let mut skip = 0;
        loop {
            match self.frame_at(skip, ended) {
                Found::Frame { head, len, secs } => {
                    // The time of the last packet that began up to here is that of the first
                    // frame beginning in it.
                    while self.marks.front().is_some_and(|m| m.0 <= skip) {
                        self.time = self.marks.pop_front().map_or(0.0, |m| m.1);
                        self.places.pop_front();
                    }
                    let frame = (self.buf[skip + head..skip + len].to_vec(), self.time);
                    self.time += secs;
                    self.drop_front(skip + len);
                    return Ok(Some(frame));
                }
                Found::Nothing => skip += 1,
                Found::More if ended => return Ok(None),
                Found::More => {
                    self.drop_front(skip);
                    skip = 0;
                    ended = !self.fill()?;
                }
            }
        }
    }

    fn drop_front(&mut self, n: usize) {
        self.buf.drain(..n);
        self.marks.iter_mut().for_each(|m| m.0 = m.0.saturating_sub(n));
    }

    /// Looks for a frame at `at`; what follows must look like one too, so that chance doesn't.
    fn frame_at(&self, at: usize, ended: bool) -> Found {
        let b = &self.buf[at..];
        if b.is_empty() {
            return Found::More;
        }
        match self.framing {
            // A mark stands in front of every one.
            Framing::Pieces => {
                let len = self.marks.iter().find(|m| m.0 > at).map_or(b.len(), |m| m.0 - at);
                Found::Frame { head: 0, len, secs: 0.0 }
            }
            Framing::Stamped => match self.marks.iter().find(|m| m.0 > at) {
                Some(m) => Found::Frame { head: 0, len: m.0 - at, secs: 0.0 },
                None if ended => Found::Frame { head: 0, len: b.len(), secs: 0.0 },
                None => Found::More,
            },
            Framing::Adts => {
                let Some((head, len, _, rate)) = adts(b) else { return if b.len() >= 7 || ended { Found::Nothing } else { Found::More } };
                match b.get(len..) {
                    Some(n) if n.len() >= 7 && adts(n).is_none() => Found::Nothing,
                    Some(n) if n.len() >= 7 || ended => Found::Frame { head, len, secs: 1024.0 / rate as f64 },
                    _ if ended => Found::Nothing,
                    _ => Found::More,
                }
            }
            Framing::Ac3 => {
                let Some((mut len, samples, rate, _)) = ac3(b) else { return if b.len() >= 6 || ended { Found::Nothing } else { Found::More } };
                // With the dependent frames after it.
                loop {
                    match b.get(len..) {
                        None if ended => return Found::Nothing,
                        None => return Found::More,
                        Some(n) if n.len() < 6 && !ended => return Found::More,
                        Some(n) => match ac3(n) {
                            Some((more, _, _, true)) => {
                                if ended && b.len() < len + more {
                                    break;
                                }
                                len += more;
                            }
                            None if n.len() >= 6 => return Found::Nothing,
                            _ => break,
                        },
                    }
                }
                Found::Frame { head: 0, len, secs: samples as f64 / rate as f64 }
            }
        }
    }

    /// Goes to a frame somewhat before `secs` (decoders need a few frames to get going), or to
    /// the last key frame at or before it.
    pub fn seek(&mut self, secs: f64) -> Result<()> {
        if let Format::Video(_) = self.format {
            return self.seek_key(secs);
        }
        let to = secs - 0.2;
        self.rewind()?;
        if to <= self.zero.1 {
            return Ok(());
        }
        if matches!(self.container, Container::Ts { .. } | Container::Ps { .. }) {
            let at = self.place_of(to)?;
            if at == 0 { self.rewind()? } else { self.go(at)? }
        }
        // The rest by reading.
        while let Some(f) = self.next()? {
            if f.1 >= to {
                self.held = Some(f);
                break;
            }
        }
        Ok(())
    }

    /// Somewhat before the first place with a time after `secs`, by halves.
    fn place_of(&mut self, secs: f64) -> Result<u64> {
        // The first stamp, which the times count from.
        while self.zero.0.is_none() && self.fill()? {}
        let (mut lo, mut hi) = (0, self.len);
        while hi - lo > 1 << 18 {
            let mid = lo + (hi - lo) / 2;
            match self.time_at(mid, hi)? {
                Some(t) if t <= secs => lo = mid,
                _ => hi = mid,
            }
        }
        Ok(lo)
    }

    /// [`Frames::seek`] for pictures.
    fn seek_key(&mut self, secs: f64) -> Result<()> {
        self.rewind()?;
        if secs <= self.zero.1 {
            return Ok(());
        }
        let end = self.place_of(secs)?;
        let (mut from, mut back) = (end, 1 << 20);
        loop {
            if from == 0 { self.rewind()? } else { self.go(from)? }
            let mut key = None;
            // Until well after it: pictures are not stored in the order they are shown in.
            while let (Some(place), Some((b, t))) = (self.place()?, self.next()?) {
                if t <= secs && video(&b).is_some() {
                    key = Some(place);
                }
                if t > secs + 1.0 || (place > end && key.is_none() && from > 0 && t > secs) {
                    break;
                }
            }
            match key {
                Some(at) => return self.go(at),
                None if from == 0 => return self.rewind(),
                None => from = from.saturating_sub(back),
            }
            back *= 2;
        }
    }

    /// Where in the file the next piece stands, `None` at the end.
    fn place(&mut self) -> Result<Option<u64>> {
        while self.places.is_empty() {
            if !self.fill()? {
                return Ok(None);
            }
        }
        Ok(self.places.front().copied())
    }

    /// The first time of the stream's that stands between two places in the file.
    fn time_at(&mut self, at: u64, end: u64) -> Result<Option<f64>> {
        self.go(at)?;
        while self.marks.is_empty() {
            if self.f.stream_position()? > end || !self.fill()? {
                return Ok(None);
            }
        }
        Ok(self.marks.front().map(|m| m.1))
    }
}

enum Found {
    /// A frame whose data starts after `head` bytes and ends after `len`.
    Frame { head: usize, len: usize, secs: f64 },
    /// No frame starts here.
    Nothing,
    /// That can't be told yet.
    More,
}

/// FFmpeg's name for the codec of the first sound stream of a file of these containers, as the
/// container says it; `None` when it has none or doesn't say.
pub fn sound_codec(path: &Path) -> Option<String> {
    let mut f = BufReader::with_capacity(1 << 16, File::open(path).ok()?);
    let mut head = Vec::new();
    (&mut f).take(1 << 14).read_to_end(&mut head).ok()?;
    f.seek(SeekFrom::Start(0)).ok()?;
    if let Some((size, sync)) = ts_layout(&head) {
        return ts_sound(&mut f, size, sync).map(String::from);
    }
    if head.starts_with(&[0, 0, 1, 0xBA]) {
        while f.stream_position().ok()? < PROBE {
            let p = next_pes(&mut f).ok()??;
            let name = match (p[3], private_id(&p)) {
                (0xBD, Some(0x0B | 0x80..=0x87)) => "ac3",
                (0xBD, Some(0x7F | 0x88..=0x8F)) => "dts",
                (0xBD, Some(0xA0..=0xAF)) => "pcm_dvd",
                (0xBD, Some(0xB0..=0xBF)) => "truehd",
                (0xC0..=0xDF, _) => "mp2",
                _ => continue,
            };
            return Some(name.into());
        }
        return None;
    }
    if head.starts_with(b"FLV\x01") {
        let mut at = u32::from_be_bytes(head[5..9].try_into().ok()?) as u64 + 4;
        while at < PROBE {
            let mut h = [0u8; 12];
            f.seek(SeekFrom::Start(at)).ok()?;
            f.read_exact(&mut h).ok()?;
            if h[0] & 0x1F == 8 {
                return Some(["pcm_s16le", "adpcm_swf", "mp3", "pcm_s16le", "nellymoser", "nellymoser", "nellymoser", "pcm_alaw", "pcm_mulaw", "unknown", "aac", "speex", "unknown", "unknown", "mp3", "unknown"][(h[11] >> 4) as usize].into());
            }
            at += 15 + u32::from_be_bytes([0, h[1], h[2], h[3]]) as u64;
        }
        return None;
    }
    if head.starts_with(b"RIFF") && head.get(8..12) == Some(b"AVI ") {
        return Some(match avi_sound(&mut f).ok()??.0 {
            0x1 => "pcm".into(),
            0x2 => "adpcm_ms".into(),
            0x50 => "mp2".into(),
            0x55 => "mp3".into(),
            0xFF | 0x1600 | 0x706D => "aac".into(),
            0x161 => "wmav2".into(),
            0x2000 => "ac3".into(),
            0x2001 => "dts".into(),
            0x674F..=0x6771 => "vorbis".into(),
            tag => format!("0x{tag:04x}"),
        });
    }
    if ac3(&head).is_some() {
        return Some("ac3".into());
    }
    None
}

/// From a transport stream's tables: the type of the first sound stream of its first program.
fn ts_sound(f: &mut impl Read, size: usize, sync: usize) -> Option<&'static str> {
    let (mut p, mut at) = ([0u8; 192], 0);
    let (mut pid, mut table) = (0u16, Vec::new());
    while at < PROBE && read(f, &mut p[..size]).ok()? {
        at += size as u64;
        let p = &p[sync..sync + 188];
        if p[0] != 0x47 || (p[1] as u16 & 0x1F) << 8 | p[2] as u16 != pid || p[3] & 0x10 == 0 {
            continue;
        }
        let from = if p[3] & 0x20 != 0 { 5 + p[4] as usize } else { 4 };
        let Some(d) = p.get(from..) else { continue };
        if p[1] & 0x40 != 0 {
            table = d.get(1 + *d.first()? as usize..).unwrap_or_default().to_vec();
        } else if !table.is_empty() {
            table.extend_from_slice(d);
        }
        let Some(len) = table.get(1..3).map(|b| (b[0] as usize & 15) << 8 | b[1] as usize) else { continue };
        // Without its checksum.
        let Some(t) = table.get(..(3 + len).saturating_sub(4)).filter(|_| table.len() >= 3 + len) else { continue };
        if pid == 0 {
            // The first program that isn't the network's.
            pid = t.get(8..)?.chunks_exact(4).find(|c| c[..2] != [0, 0]).map(|c| (c[2] as u16 & 0x1F) << 8 | c[3] as u16)?;
            table.clear();
            continue;
        }
        let mut i = 12 + ((*t.get(10)? as usize & 15) << 8 | *t.get(11)? as usize);
        while let Some(e) = t.get(i..i + 5) {
            let n = (e[3] as usize & 15) << 8 | e[4] as usize;
            let more = t.get(i + 5..i + 5 + n).unwrap_or_default();
            i += 5 + n;
            let name = match e[0] {
                3 | 4 => "mp2",
                0x0F => "aac",
                0x11 => "aac_latm",
                0x80 if more.windows(4).any(|w| w == b"HDMV") => "pcm_bluray",
                0x81 => "ac3",
                0x82 | 0x85 | 0x86 | 0x8A => "dts",
                0x83 => "truehd",
                0x84 | 0x87 | 0xA1 => "eac3",
                6 => {
                    let (mut j, mut found) = (0, None);
                    while let Some(d) = more.get(j..j + 2) {
                        let body = more.get(j + 2..j + 2 + d[1] as usize).unwrap_or_default();
                        found = match (d[0], body) {
                            (0x6A, _) | (5, b"AC-3") => Some("ac3"),
                            (0x7A, _) | (5, b"EAC3") => Some("eac3"),
                            (0x7B, _) | (5, b"DTS1" | b"DTS2" | b"DTS3") => Some("dts"),
                            (5, b"Opus") => Some("opus"),
                            (5, b"BSSD") => Some("s302m"),
                            _ => found,
                        };
                        j += 2 + d[1] as usize;
                    }
                    let Some(n) = found else { continue };
                    n
                }
                _ => continue,
            };
            return Some(name);
        }
        return None;
    }
    None
}

/// Fills `b`; false when the file ends first.
fn read(f: &mut impl Read, b: &mut [u8]) -> Result<bool> {
    match f.read_exact(b) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => Ok(false),
        Err(e) => Err(e.into()),
    }
}

/// An MPEG audio frame's layer.
fn layer(b: &[u8]) -> Option<u8> {
    match b {
        [0xFF, h, ..] if h & 0xE0 == 0xE0 && h >> 1 & 3 != 0 => Some(4 - (h >> 1 & 3)),
        _ => None,
    }
}

/// The first sound stream of a transport stream, when it is AAC (ADTS), AC-3 or MPEG audio.
fn find_ts(f: &mut BufReader<File>, size: usize, sync: usize) -> Result<Option<(u16, Framing, Format)>> {
    f.seek(SeekFrom::Start(0))?;
    let mut p = [0u8; 192];
    let mut at = 0;
    while at < PROBE && read(f, &mut p[..size])? {
        at += size as u64;
        let p = &p[sync..sync + 188];
        if p[0] != 0x47 || p[1] & 0x40 == 0 || p[3] & 0x10 == 0 {
            continue;
        }
        let from = if p[3] & 0x20 != 0 { 5 + p[4] as usize } else { 4 };
        let Some(d) = p.get(from..).filter(|d| d.starts_with(&[0, 0, 1])) else { continue };
        let Some((start, _)) = pes_header(d) else { continue };
        let (framing, format) = match (d[3], d.get(start..).unwrap_or_default()) {
            (0xBD | 0xFD | 0xC0..=0xDF, b) if b.starts_with(&[0x0B, 0x77]) => (Framing::Ac3, Format::Ac3),
            (0xC0..=0xDF, b) if adts(b).is_some() => (Framing::Adts, Format::Aac(Vec::new())),
            (0xC0..=0xDF, b) if layer(b).is_some() => (Framing::Stamped, Format::Mpeg(layer(b).unwrap_or(2))),
            // Other sound comes first: the system's.
            (0xC0..=0xDF, _) | (0xBD | 0xFD, [0x7F, 0xFE, ..]) => return Ok(None),
            _ => continue,
        };
        return Ok(Some(((p[1] as u16 & 0x1F) << 8 | p[2] as u16, framing, format)));
    }
    Ok(None)
}

/// The next PES packet of a program stream, header included.
fn next_pes(f: &mut BufReader<File>) -> Result<Option<Vec<u8>>> {
    let mut code = u32::MAX;
    loop {
        let mut b = [0u8; 1];
        if !read(f, &mut b)? {
            return Ok(None);
        }
        code = code << 8 | b[0] as u32;
        if code >> 8 == 1 && (0xBD..=0xEF).contains(&b[0]) {
            let mut len = [0u8; 2];
            if !read(f, &mut len)? {
                return Ok(None);
            }
            let mut p = vec![0; 6 + u16::from_be_bytes(len) as usize];
            p[..6].copy_from_slice(&[0, 0, 1, b[0], len[0], len[1]]);
            return Ok(read(f, &mut p[6..])?.then_some(p));
        }
    }
}

/// The first sound stream of a program stream, when it is AC-3 or MPEG audio: its number and,
/// for AC-3 on DVDs, the number in front of its data.
#[allow(clippy::type_complexity)]
fn find_ps(f: &mut BufReader<File>) -> Result<Option<(u8, Option<u8>, Format)>> {
    f.seek(SeekFrom::Start(0))?;
    while f.stream_position()? < PROBE {
        let Some(p) = next_pes(f)? else { break };
        match p[3] {
            0xBD => {
                let data = pes_header(&p).and_then(|h| p.get(h.0..)).unwrap_or_default();
                if data.starts_with(&[0x0B, 0x77]) {
                    return Ok(Some((0xBD, None, Format::Ac3)));
                }
                match private_id(&p) {
                    Some(id @ 0x80..=0x87) => return Ok(Some((0xBD, Some(id), Format::Ac3))),
                    // DTS and PCM
                    Some(0x88..=0x8F | 0xA0..=0xBF) => return Ok(None),
                    _ => {}
                }
            }
            // Packets may start in the middle of a frame; one of the first has a frame's start.
            id @ 0xC0..=0xDF => {
                let data = pes_header(&p).and_then(|h| p.get(h.0..)).unwrap_or_default();
                if let Some(l) = data.windows(2).find_map(layer) {
                    return Ok(Some((id, None, Format::Mpeg(l))));
                }
            }
            _ => {}
        }
    }
    Ok(None)
}

/// The first sound stream of an AVI when it is AC-3, as its chunks are named, and its length.
#[allow(clippy::type_complexity)]
fn find_avi(f: &mut BufReader<File>) -> Result<Option<([u8; 2], Option<f64>)>> {
    Ok(avi_sound(f)?.filter(|s| s.0 == 0x2000 && s.1 < 100).map(|(_, n, secs)| ([b'0' + n / 10, b'0' + n % 10], (secs > 0.0).then_some(secs))))
}

/// The first sound stream of an AVI: its format's number, its own and its length.
fn avi_sound(f: &mut BufReader<File>) -> Result<Option<(u16, u8, f64)>> {
    f.seek(SeekFrom::Start(12))?;
    let mut head = Vec::new();
    f.take(1 << 20).read_to_end(&mut head)?;
    let le = |b: &[u8], at: usize| b.get(at..at + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]));
    let (mut i, mut n, mut sound) = (0usize, 0u8, None);
    while let Some(size) = le(&head, i + 4) {
        let (id, data) = (&head[i..i + 4], head.get(i + 8..).unwrap_or_default());
        match id {
            b"LIST" if data.starts_with(b"hdrl") || data.starts_with(b"strl") => {
                i += 12;
                continue;
            }
            b"LIST" if data.starts_with(b"movi") => break,
            b"strh" => {
                n = n.saturating_add(1);
                let (scale, rate, count) = (le(data, 20).unwrap_or(0), le(data, 24).unwrap_or(0), le(data, 32).unwrap_or(0));
                sound = data.starts_with(b"auds").then(|| if rate > 0 { count as f64 * scale as f64 / rate as f64 } else { 0.0 });
            }
            b"strf" => {
                if let Some(secs) = sound {
                    return Ok(data.get(..2).map(|t| (u16::from_le_bytes([t[0], t[1]]), n.saturating_sub(1), secs)));
                }
            }
            _ => {}
        }
        i = i.checked_add(8 + size as usize + (size & 1) as usize).ok_or_else(|| anyhow!("a broken AVI"))?;
    }
    Ok(None)
}
