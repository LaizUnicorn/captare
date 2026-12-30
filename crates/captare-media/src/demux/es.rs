//! The compressed sound of containers the other demuxers don't read (MPEG transport and program
//! streams, FLV, AVI) and of bare .aac and .ac3 files, frame by frame, and the pictures of the
//! MPEG streams. For Captare's own decoders, as the systems lack some of those formats and
//! change others on the way, and for GStreamer's, whose own demuxers get the times after a seek
//! wrong in MPEG streams.
//!
//! What FFmpeg takes for a stream, how it finds the pieces in one and when it has them play is a
//! Rust port of FFmpeg (LGPL-2.1-or-later), see NOTICE.

use std::collections::VecDeque;
use std::fs::File;
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::path::Path;

use anyhow::{Result, anyhow};

#[cfg(feature = "worker")]
use super::start::pes_dts;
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
    /// With its STREAMINFO.
    Flac(Vec<u8>),
    /// With its headers, as Matroska keeps them.
    Vorbis(Vec<u8>),
    Opus(Vec<u8>),
    /// Plain samples: FFmpeg's name for them, the rate and how many channels.
    Pcm(&'static str, u32, u16),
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
    /// For pictures, how many came before, and how long each one lasts.
    Avi { stream: [u8; 2], count: u32, frame: f64 },
    /// AC-3 dressed as PCM for a digital output (IEC 61937).
    Wav,
    Bare,
    Ogg,
}

/// How the frames stand in the data.
#[derive(Clone, Copy, PartialEq)]
enum Framing {
    Adts,
    Ac3,
    /// MPEG audio, in files of nothing else that begin in the middle of a frame.
    Mpeg,
    Flac,
    /// Each piece of data is a frame.
    Pieces,
    /// Opus, with the header it has in transport streams.
    Opus,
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
    /// Of sound: where the piece stands that the last marked frame began in, how many began
    /// since, and what was added to its time for a clock that started again.
    began: (u64, usize, i64),
    /// The stream's last transport packet.
    packet: [u8; 188],
    /// Whether a packet that starts a frame's data was seen since the last seek.
    started: bool,
    /// The stream's first stamp, once seen, and the seconds it stands for.
    zero: (Option<i64>, f64),
    /// Read while seeking, or to set the first frames' times right.
    held: VecDeque<(Vec<u8>, f64)>,
    /// Whether nothing was read yet since the beginning of a stream of frames, and how
    /// many bytes that belong to no frame were passed over.
    fresh: bool,
    lost: usize,
    /// Whether a stamp was passed since the beginning or a seek.
    stamped: bool,
    sound_only: bool,
    more: More,
}

/// What only some files of nothing but sound say.
#[derive(Default)]
struct More {
    /// Where their frames begin.
    first: u64,
    /// The samples of an encoder's start that are not played, and how many are.
    lead: Option<u32>,
    rate: Option<u32>,
    played: Option<u64>,
    /// The bytes of an AVI's sound that count as one for its clock; 0 when each chunk does (and
    /// `u32::MAX` when each but an empty one does).
    align: u32,
    /// When an AVI's first picture is stored at, if not at 0.
    begin: f64,
    flac: Option<crate::audio::flac::Info>,
    ogg: Option<Box<super::ogg::Ogg>>,
    /// An AVI's Vorbis: how long its packets are, and the sample the next one starts at.
    vorbis: Option<(crate::audio::vorbis::Sizes, u32, Option<i64>)>,
    /// An FLV's H.264, and an AVI's that is written as in MP4: the size of its units' lengths, and its parameter sets as a stream has them.
    avc: Option<(usize, Vec<u8>)>,
    #[cfg(all(any(windows, target_os = "linux"), feature = "worker"))]
    path: std::path::PathBuf,
    /// How much of a bare file is read at once.
    piece: u64,
    /// Whether an FLV's sound said what it is.
    told: bool,
    /// The last stamp read, and where the clock starts again.
    before: Option<i64>,
    #[cfg(all(any(windows, target_os = "linux"), feature = "worker"))]
    restarts: Option<std::sync::Arc<super::clock::Restarts>>,
}

impl More {
    /// Of a transport or program stream.
    #[allow(unused_variables)]
    fn stream(path: &Path) -> More {
        More {
            #[cfg(all(any(windows, target_os = "linux"), feature = "worker"))]
            path: path.to_path_buf(),
            #[cfg(all(any(windows, target_os = "linux"), feature = "worker"))]
            restarts: super::clock::restarts(path, false),
            ..Default::default()
        }
    }
}

/// A frame of AAC, AC-3 or MPEG audio, as its header has it.
#[cfg(feature = "worker")]
pub(super) struct SoundFrame {
    pub len: usize,
    pub samples: u32,
    pub rate: u32,
    pub ac3: bool,
    /// Part of the one before.
    pub dependent: bool,
}

/// The kinds of sound in such streams.
#[cfg(feature = "worker")]
#[derive(Clone, Copy, PartialEq, Debug)]
pub(super) enum SoundKind {
    Aac,
    Ac3,
    Mpeg,
    Other,
}

#[cfg(feature = "worker")]
impl SoundKind {
    /// What `b`, a part of a stream from anywhere in it, has the most frames of in a row, and
    /// their rate.
    pub fn of(b: &[u8]) -> (SoundKind, u32) {
        let row = |kind: SoundKind| {
            let (mut most, mut at) = ((0, 0), 0);
            while at < b.len() {
                let (mut n, mut end, mut rate) = (0, at, 0);
                while let Some(f) = b.get(end..).and_then(|b| kind.frame(b)) {
                    (n, end, rate) = (n + 1, end + f.len, f.rate);
                }
                if n > most.0 {
                    most = (n, rate);
                }
                at = if n > 2 { end } else { at + 1 };
            }
            most
        };
        // (The last of equals.)
        [SoundKind::Aac, SoundKind::Ac3, SoundKind::Mpeg].map(|k| (row(k), k)).into_iter().filter(|r| r.0.0 > 0).max_by_key(|r| r.0.0).map_or((SoundKind::Other, 0), |r| (r.1, r.0.1))
    }

    /// The frame that begins `b`.
    pub fn frame(self, b: &[u8]) -> Option<SoundFrame> {
        match self {
            SoundKind::Aac => adts(b).map(|(_, len, _, rate)| SoundFrame { len, samples: 1024, rate, ac3: false, dependent: false }),
            SoundKind::Ac3 => ac3(b).map(|(len, samples, rate, dependent)| SoundFrame { len, samples, rate, ac3: true, dependent }),
            SoundKind::Mpeg => mpeg(b).map(|(len, samples, rate, _)| SoundFrame { len, samples, rate, ac3: false, dependent: false }),
            SoundKind::Other => None,
        }
    }
}

/// The largest piece of sound data taken from a container, and how much of a file is looked
/// through for its sound (FFmpeg's probesize).
const MOST: usize = 1 << 20;
const PROBE: u64 = 5_000_000;
/// How many seconds of an MPEG stream FFmpeg looks at for its rate (`max_analyze_duration`).
#[cfg(feature = "worker")]
pub(super) const ANALYZED: i64 = 5;
/// FFmpeg's `MAX_PES_PAYLOAD`: longer ones come in several parts.
#[cfg(feature = "worker")]
pub(super) const LONG: usize = 200 * 1024;
/// MPEG's clock, and where its 33 bits start again.
pub(super) const CLOCK: i64 = 90_000;
pub(super) const WRAP: i64 = 1 << 33;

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

/// Whether a file begins like none of the kinds that have a name in front.
fn strange(head: &[u8]) -> bool {
    !head.get(4..8).is_some_and(|b| b.iter().all(u8::is_ascii_alphanumeric)) && ![&b"ID3"[..], b"RIFF", b"OggS", b"fLaC", b"FORM", b"\x1A\x45\xDF\xA3", b"\x30\x26\xB2\x75", b"caff", b"\x89PNG"].iter().any(|m| head.starts_with(m))
}

/// An MPEG audio frame's length, its samples, rate and layer.
fn mpeg(b: &[u8]) -> Option<(usize, u32, u32, u8)> {
    let h = b.get(..4)?;
    let layer = layer(h)?;
    // MPEG-1, or the half and quarter rates of MPEG-2 and 2.5.
    let version = match h[1] >> 3 & 3 {
        3 => 0,
        2 => 1,
        0 => 2,
        _ => return None,
    };
    let rate = *[44100u32, 48000, 32000].get((h[2] >> 2 & 3) as usize)? >> version;
    let kbps: &[usize; 14] = match (version, layer) {
        (0, 1) => &[32, 64, 96, 128, 160, 192, 224, 256, 288, 320, 352, 384, 416, 448],
        (0, 2) => &[32, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 384],
        (0, _) => &[32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320],
        (_, 1) => &[32, 48, 56, 64, 80, 96, 112, 128, 144, 160, 176, 192, 224, 256],
        _ => &[8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160],
    };
    let bits = kbps.get((h[2] as usize >> 4).checked_sub(1)?)? * 1000;
    let padding = (h[2] >> 1 & 1) as usize;
    let samples = match layer {
        1 => 384,
        3 if version > 0 => 576,
        _ => 1152,
    };
    let len = if layer == 1 { (bits * 12 / rate as usize + padding) * 4 } else { bits * samples as usize / 8 / rate as usize + padding };
    Some((len, samples, rate, layer))
}

/// Where the first whole frame is in a file that begins in the middle of one: a row of them
/// has to follow. `frame` gives a frame's length, its samples and rate. With the bytes a second
/// takes, as far as the beginning says.
fn cut_start(head: &[u8], frame: impl Fn(&[u8]) -> Option<(usize, u32, u32)>) -> Option<(usize, f64)> {
    (1..head.len().min(4096)).find_map(|start| {
        let (mut at, mut n, mut rate) = (start, 0, None);
        let mut secs = 0.0;
        while let Some(b) = head.get(at..).filter(|b| b.len() >= 7) {
            let Some((len, samples, r)) = frame(b).filter(|f| *rate.get_or_insert(f.2) == f.2) else { break };
            secs += samples as f64 / r as f64;
            at += len;
            n += 1;
        }
        (n > 3).then(|| (start, (at - start) as f64 / secs))
    })
}

/// Where the first AC-3 or E-AC-3 frame of a bare file is, and the bytes a second takes. A
/// recording may begin in the middle of a frame; then a row of them has to follow.
fn bare_ac3(head: &[u8]) -> Option<(usize, f64)> {
    let row = |start: usize| {
        let (mut at, mut frames, mut parts, mut size) = (start, 0, 0, None);
        let (mut bytes, mut secs) = (0, 0.0);
        while let Some(b) = head.get(at..).filter(|b| b.len() >= 6) {
            let Some((len, samples, rate, dependent)) = ac3(b) else {
                // Damage after a good beginning.
                if parts > if start == 0 { 1 } else { 2 } {
                    break;
                }
                return None;
            };
            if dependent && frames == 0 {
                return None;
            }
            if !dependent {
                // All the parts of the frames before.
                if frames > 0 {
                    size = Some(bytes as f64 / secs);
                }
                frames += 1;
                secs += samples as f64 / rate as f64;
            }
            parts += 1;
            bytes += len;
            at += len;
        }
        (parts > if start == 0 { 0 } else { 2 }).then(|| (start, size.unwrap_or(bytes as f64 / secs)))
    };
    (0..head.len().min(2 * 4096)).find_map(row)
}

/// A FLAC file's first frame, what its STREAMINFO says and that itself.
#[allow(clippy::type_complexity)]
fn flac_start(f: &mut BufReader<File>, head: &[u8]) -> Result<Option<(u64, crate::audio::flac::Info, Vec<u8>)>> {
    let mut at = id3(head);
    let mut h = [0; 4];
    f.seek(SeekFrom::Start(at))?;
    if !read(f, &mut h)? || &h != b"fLaC" {
        return Ok(None);
    }
    at += 4;
    let mut found = None;
    loop {
        f.seek(SeekFrom::Start(at))?;
        if !read(f, &mut h)? {
            return Ok(None);
        }
        let size = u32::from_be_bytes([0, h[1], h[2], h[3]]) as u64;
        if h[0] & 0x7F == 0 && size >= 34 {
            let mut b = vec![0; 34];
            if !read(f, &mut b)? {
                return Ok(None);
            }
            found = crate::audio::flac::Info::new(&b).map(|i| (i, b));
        }
        at += 4 + size;
        if h[0] >> 7 == 1 {
            break;
        }
    }
    Ok(found.map(|(i, b)| (at, i, b)))
}

/// How long the notes in front of a file (ID3) are.
fn id3(head: &[u8]) -> u64 {
    match head.get(..10) {
        Some(b) if b.starts_with(b"ID3") => 10 + b[6..10].iter().fold(0u64, |s, x| s << 7 | (x & 0x7F) as u64) + if b[5] & 0x10 != 0 { 10 } else { 0 },
        _ => 0,
    }
}

/// A bare MP3 file's first frame, the padding its encoder notes, and its length: the frame that
/// only describes the file is not played. As FFmpeg's `mp3_parse_vbr_tags`.
fn mp3_start(f: &mut BufReader<File>, file: u64) -> Result<Option<(More, Option<f64>)>> {
    let mut b = Vec::new();
    f.seek(SeekFrom::Start(0))?;
    f.take(10).read_to_end(&mut b)?;
    let at = id3(&b);
    b.clear();
    f.seek(SeekFrom::Start(at))?;
    f.take(1 << 14).read_to_end(&mut b)?;
    let Some((len, samples, rate, 3)) = mpeg(&b) else { return Ok(None) };
    // Another one has to follow.
    if b.get(len..).is_none_or(|n| n.len() >= 4 && mpeg(n).is_none_or(|n| (n.2, n.3) != (rate, 3))) {
        return Ok(None);
    }
    let side = match (b[1] >> 3 & 3 == 3, b[3] >> 6 == 3) {
        (true, false) => 32,
        (false, true) => 9,
        _ => 17,
    };
    let tag = &b[(4 + side).min(len)..len];
    if tag.starts_with(b"Xing") || tag.starts_with(b"Info") {
        let flags = tag.get(7).copied().unwrap_or(0);
        let frames = tag.get(8..12).filter(|_| flags & 1 != 0).map(|n| u32::from_be_bytes([n[0], n[1], n[2], n[3]]) as u64);
        let encoder = 8 + [(1, 4), (2, 4), (4, 100), (8, 4)].iter().filter(|(bit, _)| flags & bit != 0).map(|(_, n)| n).sum::<usize>();
        let mut more = More { first: at + len as u64, rate: Some(rate), ..More::default() };
        let mut all = frames.map(|n| n * samples as u64);
        if let Some(e) = tag.get(encoder..encoder + 24)
            && [&b"LAME"[..], b"Lavf", b"Lavc"].contains(&&e[..4])
        {
            let (start, end) = ((e[21] as u64) << 4 | e[22] as u64 >> 4, (e[22] as u64 & 15) << 8 | e[23] as u64);
            // With what the decoder is late by.
            more.lead = Some(start as u32 + 529);
            all = all.and_then(|n| n.checked_sub(start + end)).filter(|n| *n > 0);
            more.played = all;
        }
        return Ok(Some((more, all.map(|n| n as f64 / rate as f64))));
    }
    let more = More { first: at, ..More::default() };
    // How many bytes a second takes, by the first frames.
    let (mut i, mut n) = (0, 0);
    while let Some((len, samples, ..)) = b.get(i..).and_then(mpeg).filter(|h| (h.2, h.3) == (rate, 3)) {
        i += len;
        n += samples as u64;
    }
    Ok(Some((more, (n > 0).then(|| (file - at) as f64 / i as f64 * n as f64 / rate as f64))))
}

struct Wav {
    tag: u16,
    channels: u16,
    rate: u32,
    /// How many bytes a second takes.
    second: u32,
    extra: Vec<u8>,
    /// Where its sound is.
    first: u64,
    end: u64,
}

/// A WAV file of MP2, MP3, FLAC or 64-bit samples.
fn wav(head: &[u8], file: u64) -> Option<Wav> {
    if !head.starts_with(b"RIFF") || head.get(8..12) != Some(b"WAVE") {
        return None;
    }
    let le = |at: usize| head.get(at..at + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]));
    let (mut at, mut found) = (12, None);
    loop {
        let (id, size) = (head.get(at..at + 4)?, le(at + 4)? as usize);
        let data = at + 8;
        if id == b"fmt " {
            let short = |i: usize| head.get(data + i..data + i + 2).map(|b| u16::from_le_bytes([b[0], b[1]]));
            let tag = if short(0)? == 0xFFFE { short(24)? } else { short(0)? };
            let (channels, rate, second) = (short(2)?, le(data + 4)?, le(data + 8)?);
            // (Other PCM Windows reads.)
            let tag = match pcm_tag(tag, short(14)?) {
                Some(t) if matches!(t, DOUBLE) || matches!(tag, 6 | 7) => t,
                _ => tag,
            };
            if !(matches!(tag, 0x50 | 0x55 | FLAC) || own_pcm(tag).is_some()) || channels == 0 || rate == 0 {
                return None;
            }
            let extra = head.get(data + 18..data.checked_add(size)?).unwrap_or_default().to_vec();
            found = Some(Wav { tag, channels, rate, second, extra, first: 0, end: 0 });
        } else if id == b"data" {
            let first = data as u64;
            // (A recording that was cut short says 0 or the most there can be.)
            let end = if size == 0 || size == u32::MAX as usize { file } else { file.min(first + size as u64) };
            return found.map(|w| Wav { first, end, ..w });
        }
        at = data.checked_add(size)?.checked_add(size & 1)?;
    }
}

/// Where in a WAV file AC-3 dressed as PCM begins: what looks like 16-bit stereo is a burst
/// every 1536 samples, with a frame in it whose bytes are swapped.
fn wav_ac3(head: &[u8]) -> Option<usize> {
    if !head.starts_with(b"RIFF") || head.get(8..12) != Some(b"WAVE") {
        return None;
    }
    let at = head.windows(6).position(|w| w == BURST)?;
    let next = head.get(at + 6144..).is_none_or(|b| b.len() < 6 || b.starts_with(&BURST));
    let frame: Vec<u8> = head.get(at + 8..at + 16)?.as_chunks::<2>().0.iter().flat_map(|w| [w[1], w[0]]).collect();
    (next && ac3(&frame).is_some()).then_some(at)
}

/// What an AC-3 burst starts with: two sync words and its kind (whose upper bits vary).
const BURST: [u8; 6] = [0x72, 0xF8, 0x1F, 0x4E, 1, 0];

/// FFmpeg's name for the codec of a piece of video that starts with a key frame, `None` when
/// it doesn't.
pub(super) fn video(b: &[u8]) -> Option<&'static str> {
    // (H.264 written as in MP4 has lengths that look like codes: 00 00 01 B3 is a unit of 435
    // bytes. So the headers must make sense: an MPEG sequence header its sizes, rate and marker
    // bit and an extension, group, notes or picture next; a parameter set a known profile and a
    // picture's set after it.)
    let at = |w: &[u8]| w.as_ptr() as usize - b.as_ptr() as usize;
    let sequence = |i: usize| {
        let h = b.get(i + 4..i + 12)?;
        let (width, height) = ((h[0] as u16) << 4 | (h[1] >> 4) as u16, ((h[1] & 15) as u16) << 8 | h[2] as u16);
        // (Where the piece ends first, what comes next is not known.)
        let next = b.get(i + 12..(i + 200).min(b.len()))?.windows(4).find(|w| w[..3] == [0, 0, 1]).map(|w| w[3]);
        let next = match next {
            Some(c) => matches!(c, 0 | 0xB2 | 0xB5 | 0xB8),
            None => b.len() < i + 200,
        };
        (width > 0 && height > 0 && matches!(h[3] >> 4, 1..=14) && matches!(h[3] & 15, 1..=8) && h[6] & 0x20 != 0 && next).then_some(())
    };
    let sps = |i: usize| {
        const PROFILES: [u8; 16] = [44, 66, 77, 83, 86, 88, 100, 110, 118, 122, 128, 134, 135, 138, 139, 244];
        let profile = *b.get(i + 4)?;
        let set = b[i + 4..].windows(4).any(|w| w[..3] == [0, 0, 1] && matches!(w[3] & 0x9F, 8));
        (PROFILES.contains(&profile) && set).then_some(())
    };
    let mut codes = b.windows(5).filter(|w| w[..3] == [0, 0, 1]);
    // A picture of MPEG-4 Part 2, whose other codes mean something else in MPEG-1 and MPEG-2: with
    // the description of its layer.
    if codes.clone().any(|w| w[3] == 0xB6) {
        return codes.any(|w| matches!(w[3], 0x20..=0x2F)).then_some("mpeg4");
    }
    codes.clone().find_map(|w| match (w[3], w[4]) {
        (0xB3, _) if sequence(at(w)).is_some() => Some(if codes.any(|w| w[3] == 0xB5) { "mpeg2video" } else { "mpeg1video" }),
        // Parameter sets. (MPEG-2's slices have codes like H.264's, but come after 0 or B3.)
        (0x27 | 0x47 | 0x67, _) if sps(at(w)).is_some() => Some("h264"),
        // (All of them, and a VPS with its 16 bits that are always set: H.264 written as in MP4
        // has lengths that look like the codes.)
        (0x40 | 0x42, 1) if codes.clone().any(|w| (w[3], w[4]) == (0x44, 1)) && codes.any(|w| (w[3], w[4]) == (0x40, 1) && b.get(at(w) + 7..at(w) + 9) == Some(&[0xFF, 0xFF])) => Some("hevc"),
        (0, _) => Some(""),
        _ => None,
    }).filter(|c| !c.is_empty())
}

/// Whether an MPEG transport or program stream has pictures but, for as long as it is looked into, no
/// key frame to begin with, as after a cut behind the last one.
#[cfg(feature = "worker")]
pub fn keyless(path: &Path) -> bool {
    let has = || {
        let mut f = BufReader::with_capacity(1 << 16, File::open(path).ok()?);
        let mut head = Vec::new();
        (&mut f).take(1 << 14).read_to_end(&mut head).ok()?;
        f.seek(SeekFrom::Start(0)).ok()?;
        Frames::video_container(&mut f, &head).ok()?
    };
    has().is_some() && Frames::open_video(path).is_ok_and(|f| f.is_none())
}

/// Whether an MPEG transport or program stream or an FLV holds no pictures at all, in the whole
/// file: what is left of a recording cut after its last key frame may say there is video, and
/// FFmpeg writes only the sound of it. (`false` for other files.)
pub fn pictureless(path: &Path) -> bool {
    let empty = || -> Result<bool> {
        let mut f = BufReader::with_capacity(1 << 16, File::open(path)?);
        let mut head = Vec::new();
        (&mut f).take(1 << 14).read_to_end(&mut head)?;
        f.seek(SeekFrom::Start(0))?;
        if head.starts_with(b"FLV\x01") {
            let mut at = u32::from_be_bytes(head.get(5..9).ok_or_else(|| anyhow!("a short FLV"))?.try_into()?) as u64 + 4;
            let mut h = [0u8; 16];
            loop {
                f.seek(SeekFrom::Start(at))?;
                if !read(&mut f, &mut h[..11])? {
                    return Ok(true);
                }
                if h[0] & 0x1F == 9 {
                    if !read(&mut f, &mut h[11..])? {
                        return Ok(true);
                    }
                    // (Not H.264's settings, nor its end.)
                    if h[11] & 15 != 7 || h[12] == 1 {
                        return Ok(false);
                    }
                }
                at += 11 + u32::from_be_bytes([0, h[1], h[2], h[3]]) as u64 + 4;
            }
        }
        if ts_layout(&head).is_none() && !head.starts_with(&[0, 0, 1, 0xBA]) {
            return Ok(false);
        }
        Ok(Frames::video_container_within(&mut f, &head, u64::MAX)?.is_none())
    };
    empty().unwrap_or(false)
}

impl Frames {
    /// Where the first video stream of an MPEG transport or program stream is, `None` in others.
    fn video_container(f: &mut BufReader<File>, head: &[u8]) -> Result<Option<Container>> {
        Self::video_container_within(f, head, PROBE)
    }

    /// [`Frames::video_container`], looking `limit` bytes far.
    fn video_container_within(f: &mut BufReader<File>, head: &[u8], limit: u64) -> Result<Option<Container>> {
        Ok(if let Some((size, sync)) = ts_layout(head) {
            let mut p = [0u8; 192];
            let mut at = 0;
            loop {
                if at >= limit || !read(f, &mut p[..size])? {
                    return Ok(None);
                }
                at += size as u64;
                let p = &p[sync..sync + 188];
                let from = if p[3] & 0x20 != 0 { 5 + p[4] as usize } else { 4 };
                if p[0] == 0x47 && p[1] & 0x40 != 0 && p[3] & 0x10 != 0 && matches!(p.get(from..), Some([0, 0, 1, 0xE0..=0xEF, ..])) {
                    break Some(Container::Ts { size, sync, pid: (p[1] as u16 & 0x1F) << 8 | p[2] as u16, counter: None });
                }
            }
        } else if head.starts_with(&[0, 0, 1, 0xBA]) {
            loop {
                match next_pes(f)? {
                    Some(p) if p[3] >= 0xE0 => break Some(Container::Ps { id: p[3], sub: None }),
                    Some(_) if f.stream_position()? < limit => {}
                    _ => return Ok(None),
                }
            }
        } else {
            return Ok(None);
        })
    }

    /// The first pictures of an MPEG transport or program stream, `None` for other files and
    /// codecs.
    pub fn open_video(path: &Path) -> Result<Option<Frames>> {
        let f = File::open(path)?;
        let len = f.metadata()?.len();
        let mut f = BufReader::with_capacity(1 << 16, f);
        let mut head = Vec::new();
        (&mut f).take(1 << 14).read_to_end(&mut head)?;
        f.seek(SeekFrom::Start(0))?;
        let Some(mut container) = Self::video_container(&mut f, &head)? else { return Ok(None) };
        if let Container::Ts { counter, .. } = &mut container {
            *counter = None;
        }
        // (None may say when. Then they start with the file.)
        let s = super::start::start(path).unwrap_or_default();
        let v = s.video.unwrap_or(0.0);
        let duration = s.video_last.into_iter().chain(s.audio_last).reduce(f64::max);
        let mut s = Frames { f, len, container, framing: Framing::Stamped, format: Format::Video(""), duration, buf: Vec::new(), marks: VecDeque::new(), places: VecDeque::new(), time: 0.0, began: (0, 0, 0), packet: [0; 188], started: false, zero: (None, v), held: VecDeque::new(), fresh: false, lost: 0, stamped: false, sound_only: false, more: More::stream(path) };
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

    /// The pictures of an AVI's first video stream when it is H.264, MPEG-1, MPEG-2 or MPEG-4, and
    /// how many it has in a second. Their times are those they are stored at, not shown at: the same
    /// ones, but for their order.
    pub fn open_avi_video(path: &Path) -> Result<Option<(Frames, (u32, u32))>> {
        let f = File::open(path)?;
        let len = f.metadata()?.len();
        let mut f = BufReader::with_capacity(1 << 16, f);
        let mut head = [0; 12];
        if !read(&mut f, &mut head)? || &head[..4] != b"RIFF" || &head[8..] != b"AVI " {
            return Ok(None);
        }
        let Some((v, info)) = avi_video(&mut f).filter(|v| matches!(v.0.codec, "h264" | "mpeg1video" | "mpeg2video" | "mpeg4")) else { return Ok(None) };
        let (scale, rate) = info.rate;
        if scale == 0 || rate == 0 {
            return Ok(None);
        }
        let frame = scale as f64 / rate as f64;
        let container = Container::Avi { stream: [b'0' + info.number / 10, b'0' + info.number % 10], count: 0, frame };
        let duration = (info.count > 0).then(|| (info.count - 1) as f64 * frame);
        let more = More { avc: if v.codec == "h264" { crate::avc::as_stream(&v.extradata) } else { None }, ..Default::default() };
        let mut s = Frames { f, len, container, framing: Framing::Pieces, format: Format::Video(v.codec), duration, buf: Vec::new(), marks: VecDeque::new(), places: VecDeque::new(), time: 0.0, began: (0, 0, 0), packet: [0; 188], started: false, zero: (None, 0.0), held: VecDeque::new(), fresh: false, lost: 0, stamped: false, sound_only: false, more };
        s.rewind()?;
        #[cfg(feature = "worker")]
        let rate = if rate as u64 >= 101 * scale as u64 { s.avi_rate((rate, scale))? } else { (rate, scale) };
        #[cfg(not(feature = "worker"))]
        let rate = (rate, scale);
        // Then only the others' times are right.
        #[cfg(feature = "worker")]
        if v.codec == "h264" && s.avi_hole()? {
            let mut at = [0.0; 3];
            for t in &mut at {
                *t = s.next()?.map_or(0.0, |p| p.1);
            }
            s.more.begin = (2.0 * at[1] - at[2]).max(0.0);
            s.rewind()?;
        }
        Ok(Some((s, rate)))
    }

    /// What an AVI counts its pictures' times in, in seconds.
    #[cfg(feature = "worker")]
    pub fn avi_tick(&self) -> Option<f64> {
        if let Container::Avi { frame, .. } = self.container { Some(frame) } else { None }
    }

    /// Whether the first picture of an AVI lasts much longer or shorter than the next, and it has
    /// B-pictures: the AVI was cut out of a file that has the times pictures are decoded at.
    /// (Without B-pictures a picture is missing there, and the first keeps its time, as in FFmpeg.)
    #[cfg(feature = "worker")]
    pub fn avi_hole(&mut self) -> Result<bool> {
        let size = self.more.avc.as_ref().map_or(4, |a| a.0);
        let codec = if let Format::Video(c) = self.format { c } else { "" };
        let is_b = |data: &[u8]| match codec {
            "h264" => crate::colour::packet_nals(data, size).iter().any(|n| n.first().is_some_and(|h| matches!(h & 31, 1 | 5)) && crate::avc::b_slice(n)),
            // A picture header: 10 bits of temporal reference, then the kind (3 is B).
            "mpeg1video" | "mpeg2video" => data.windows(6).any(|w| w[..4] == [0, 0, 1, 0] && (w[5] >> 3) & 7 == 3),
            // A VOP header: its first 2 bits are the kind (2 is B).
            "mpeg4" => data.windows(5).any(|w| w[..4] == [0, 0, 1, 0xB6] && w[4] >> 6 == 2),
            _ => true,
        };
        let (mut at, mut b) = ([0.0; 3], false);
        for i in 0..64 {
            let Some((data, secs)) = self.next()? else { break };
            if let Some(t) = at.get_mut(i) {
                *t = secs;
            }
            b |= is_b(&data);
            if b && i >= 2 {
                break;
            }
        }
        self.rewind()?;
        let (first, next) = (at[1] - at[0], at[2] - at[1]);
        Ok(b && next > 0.0 && !(0.75 * next..1.5 * next).contains(&first))
    }

    /// The pictures in a second, by when the first ones are shown: what was copied from an MKV has
    /// times in whole milliseconds, so two of them don't tell. Those of the first [`ANALYZED`]
    /// seconds, as FFmpeg looks at them.
    #[cfg(feature = "worker")]
    pub fn stamped_rate(path: &Path) -> Option<(u32, u32)> {
        let mut frames = Frames::open_video(path).ok()??;
        // (H.264 may have a time for each field: a picture of two counts once, as FFmpeg's parser
        // joins them.)
        let mut pairs = matches!(frames.format, Format::Video("h264")).then(|| crate::fields::Pairs::of_stream(path));
        let (mut at, mut bytes) = (Vec::new(), 0);
        while bytes < PROBE as usize
            && let Ok(Some((b, t))) = frames.next()
        {
            bytes += b.len();
            if pairs.as_mut().is_some_and(|p| p.piece(&b) == crate::fields::Piece::Second) {
                continue;
            }
            let t = (t * CLOCK as f64).round() as i64;
            if at.first().is_some_and(|f| t - f >= ANALYZED * CLOCK) {
                break;
            }
            at.push(t);
        }
        at.sort_unstable();
        let r = super::rate::of_stream(crate::types::Rational::new(1, CLOCK), at.into_iter().map(|t| (t, 0)), true)?;
        let of = |n: i64| u32::try_from(n).ok().filter(|n| *n > 0);
        of(r.num).zip(of(r.den))
    }

    /// The pictures in a second of an AVI whose clock is finer than that: one copied from an MKV
    /// counts milliseconds, and has an empty chunk for every one without a new picture.
    #[cfg(feature = "worker")]
    fn avi_rate(&mut self, (rate, scale): (u32, u32)) -> Result<(u32, u32)> {
        let frame = scale as f64 / rate as f64;
        let mut at = Vec::new();
        while at.len() < 100
            && let Some((_, t)) = self.next()?
        {
            at.push((t / frame).round() as i64);
        }
        self.rewind()?;
        let Some(r) = super::rate::of_stream(crate::types::Rational::new(scale as i64, rate as i64), at.into_iter().map(|t| (t, 1)), false) else { return Ok((rate, scale)) };
        Ok(match (u32::try_from(r.num), u32::try_from(r.den)) {
            (Ok(n), Ok(d)) if n > 0 && d > 0 => (n, d),
            _ => (rate, scale),
        })
    }

    /// The pictures of an FLV when they are H.264. (GStreamer's reader doesn't say that they come
    /// whole, and without the parser of its "bad" plugins no decoder takes them then.)
    pub fn open_flv_video(path: &Path) -> Result<Option<Frames>> {
        let f = File::open(path)?;
        let len = f.metadata()?.len();
        let mut f = BufReader::with_capacity(1 << 16, f);
        let mut head = [0; 4];
        if !read(&mut f, &mut head)? || &head != b"FLV\x01" {
            return Ok(None);
        }
        let Some(avc) = video_start(path).filter(|v| v.codec == "h264").and_then(|v| crate::avc::as_stream(&v.extradata)) else { return Ok(None) };
        let Some(first) = super::start::start(path).and_then(|s| s.video) else { return Ok(None) };
        let more = More { avc: Some(avc), ..Default::default() };
        let mut s = Frames { f, len, container: Container::Flv, framing: Framing::Pieces, format: Format::Video("h264"), duration: None, buf: Vec::new(), marks: VecDeque::new(), places: VecDeque::new(), time: 0.0, began: (0, 0, 0), packet: [0; 188], started: false, zero: (None, first), held: VecDeque::new(), fresh: false, lost: 0, stamped: false, sound_only: false, more };
        s.rewind()?;
        if !s.fill()? {
            return Ok(None);
        }
        s.duration = s.flv_last()?;
        s.rewind()?;
        Ok(Some(s))
    }

    /// When the last picture of an FLV is shown, from its tags backwards.
    fn flv_last(&mut self) -> Result<Option<f64>> {
        let (mut at, mut last, mut seen) = (self.len, None::<f64>, 0);
        // (Pictures are not stored in the order they are shown in.)
        for _ in 0..1000 {
            let mut h = [0; 16];
            if at < 4 + 11 || seen == 20 {
                break;
            }
            self.f.seek(SeekFrom::Start(at - 4))?;
            self.f.read_exact(&mut h[..4])?;
            let size = u32::from_be_bytes([h[0], h[1], h[2], h[3]]) as u64;
            let Some(tag) = (at - 4).checked_sub(size).filter(|_| size >= 11) else { break };
            self.f.seek(SeekFrom::Start(tag))?;
            if let (true, Some((t, _))) = (read(&mut self.f, &mut h)?, flv_picture(&h)) {
                last = Some(last.map_or(self.flv_secs(t), |l| l.max(self.flv_secs(t))));
                seen += 1;
            }
            at = tag;
        }
        Ok(last)
    }

    fn flv_secs(&self, ms: i64) -> f64 {
        self.zero.1 + (ms - self.zero.0.unwrap_or(ms)) as f64 / 1000.0
    }

    /// [`Frames::seek_key`] in an FLV: the tags' headers are read up to the place.
    fn seek_flv_key(&mut self, secs: f64) -> Result<()> {
        // The first picture, which the times count from.
        while self.zero.0.is_none() && self.fill()? {}
        self.rewind()?;
        let mut at = self.f.stream_position()?;
        let mut key = at;
        let mut h = [0u8; 16];
        loop {
            self.f.seek(SeekFrom::Start(at))?;
            if !read(&mut self.f, &mut h)? {
                break;
            }
            if let Some((t, whole)) = flv_picture(&h) {
                // (Stored before it is shown.)
                if self.flv_secs(i32::from_be_bytes([h[7], h[4], h[5], h[6]]) as i64) > secs + 1.0 {
                    break;
                }
                if whole && self.flv_secs(t) <= secs + 1e-6 {
                    key = at;
                }
            }
            at += 15 + u32::from_be_bytes([0, h[1], h[2], h[3]]) as u64;
        }
        self.go(key)
    }

    /// How many samples the frame that starts at `time` gives, and how many of them, at its end,
    /// are not played.
    pub fn samples(&self, data: &[u8], time: f64) -> (u64, u32) {
        let Some((_, samples, rate, _)) = mpeg(data) else { return (0, 0) };
        (samples as u64, self.beyond(time, samples as u64, rate))
    }

    /// How many of `samples` from `time` on come after the end of what is played.
    pub fn beyond(&self, time: f64, samples: u64, rate: u32) -> u32 {
        if let Some(o) = &self.more.ogg {
            let end = ((time - o.link_now().1) * rate as f64).round() as i64 + samples as i64;
            return (end - o.samples().0 as i64).clamp(0, u32::MAX as i64) as u32;
        }
        let end = (time * rate as f64).round() as i64 + samples as i64;
        self.more.played.map_or(0, |p| (end - p as i64).clamp(0, u32::MAX as i64) as u32)
    }

    /// Of files joined into one, which the last frame is from, the second that one starts at, and
    /// what its sound is.
    pub fn link(&self) -> Option<(usize, f64, Format)> {
        let o = self.more.ogg.as_ref()?;
        let (n, from) = o.link_now();
        Some((n, from, ogg_format(o.headers())))
    }

    /// How many samples at the start are the encoder's, when no time says so: an FLV's Opus.
    pub fn lead(&self) -> Option<u64> {
        match (&self.container, &self.format) {
            (Container::Flv, Format::Opus(h)) => h.get(10..12).map(|b| u16::from_le_bytes([b[0], b[1]]) as u64),
            _ => None,
        }
    }

    /// Whether the sound's times are only counted from the beginning, frame by frame.
    pub fn counted(&self) -> bool {
        match self.container {
            Container::Avi { frame, .. } => frame == 0.0 || matches!(self.framing, Framing::Pieces),
            Container::Bare | Container::Ogg => true,
            _ => false,
        }
    }

    /// Whether this is an MPEG transport or program stream.
    pub fn mpeg_stream(&self) -> bool {
        matches!(self.container, Container::Ts { .. } | Container::Ps { .. })
    }

    /// Whether [`Frames::duration`] is that of nothing but this sound, by its own frames. (The
    /// systems guess, and take a file of 5 seconds for one of 56.)
    pub fn alone(&self) -> bool {
        self.sound_only && self.duration.is_some()
    }

    /// The first sound, `None` for other files and other sound.
    pub fn open(path: &Path) -> Result<Option<Frames>> {
        let f = File::open(path)?;
        let mut len = f.metadata()?.len();
        let mut f = BufReader::with_capacity(1 << 16, f);
        let mut head = Vec::new();
        (&mut f).take(1 << 14).read_to_end(&mut head)?;
        let (mut duration, mut format, mut more) = (None, Format::Ac3, More::default());
        let (container, framing) = if let Some((size, sync)) = ts_layout(&head) {
            let Some((pid, framing, found)) = find_ts(&mut f, size, sync)? else { return Ok(None) };
            format = found;
            (Container::Ts { size, sync, pid, counter: None }, framing)
        } else if head.starts_with(&[0, 0, 1, 0xBA]) {
            let Some((id, sub, found)) = find_ps(&mut f)? else { return Ok(None) };
            let framing = if found == Format::Ac3 { Framing::Ac3 } else { Framing::Mpeg };
            format = found;
            (Container::Ps { id, sub }, framing)
        } else if head.starts_with(b"FLV\x01") {
            (Container::Flv, Framing::Pieces)
        } else if head.starts_with(b"RIFF") && head.get(8..12) == Some(b"AVI ") {
            let Some((stream, secs, tag, extra)) = find_avi(&mut f)? else { return Ok(None) };
            duration = secs;
            // (A clock of bytes leaves no holes.)
            let mut frame = extra.as_ref().filter(|_| !matches!(tag, VORBIS | FLAC)).map_or(0.0, |e| e.2);
            more.align = extra.as_ref().map_or(0, |e| e.3).into();
            // Windows' reader leaves a hole of 13 ms after the first MP3 frame, and GStreamer gives
            // no sound beside video it can't read.
            if tag == VORBIS {
                let Some((rate, h, ..)) = extra else { return Ok(None) };
                // (FFmpeg's AVIs say a length of nothing for it.)
                duration = None;
                more.vorbis = crate::audio::vorbis::headers(&h).and_then(crate::audio::vorbis::Sizes::new).map(|s| (s, rate, None));
                if more.vorbis.is_none() {
                    return Ok(None);
                }
                format = Format::Vorbis(h);
            } else if tag == FLAC {
                // Windows' decoder goes on forever over the empty chunks FFmpeg puts between.
                more.align = 0;
                let Some((_, h, tick, _)) = extra.filter(|e| crate::audio::flac::Info::new(&e.1).is_some()) else { return Ok(None) };
                // On a clock of bytes (FFmpeg's writer gives one to an AVI it copies FLAC into
                // from an AVI, by the block align): each chunk is a block of the stream's one size,
                // and an empty one is no time. (Any chunk with something counts as one.)
                let tick = match crate::audio::flac::Info::new(&h).and_then(|i| i.block.map(|b| b as f64 / i.rate as f64)) {
                    _ if tick > 0.0 => tick,
                    Some(block) => {
                        more.align = u32::MAX;
                        block
                    }
                    None => return Ok(None),
                };
                (format, frame) = (Format::Flac(h), tick);
            } else if tag == AAC {
                // (As FFmpeg's reader: each chunk is a frame on the stream's clock.)
                let Some((_, h, tick, _)) = extra.filter(|e| !e.1.is_empty() && e.2 > 0.0) else { return Ok(None) };
                more.align = 0;
                (format, frame) = (Format::Aac(h), tick);
            } else if let Some((name, bytes)) = own_pcm(tag) {
                let Some((rate, h, ..)) = extra else { return Ok(None) };
                let channels = h.first().map_or(1, |c| *c as u16);
                (more.align, frame) = (bytes * channels as u32, 1.0 / rate as f64);
                format = Format::Pcm(name, rate, channels);
            } else if !matches!(tag, 0x2000 | EAC3) {
                format = Format::Mpeg(if tag == 0x50 { 2 } else { 3 });
            }
            (Container::Avi { stream, count: 0, frame }, if matches!(tag, 0x2000 | EAC3) { Framing::Ac3 } else if matches!(tag, VORBIS | FLAC | AAC) || own_pcm(tag).is_some() { Framing::Pieces } else { Framing::Mpeg })
        } else if let Some(at) = wav_ac3(&head) {
            let rate = u32::from_le_bytes(head[24..28].try_into()?).max(1);
            duration = Some((len - at as u64) as f64 / 4.0 / rate as f64);
            (Container::Wav, Framing::Ac3)
        } else if let Some(w) = wav(&head, len) {
            // Windows' reader finds no sound in one of MP3, never ends with FLAC and makes noise of
            // numbers of 64 bits.
            let framing = match w.tag {
                0x50 | 0x55 => {
                    format = Format::Mpeg(if w.tag == 0x50 { 2 } else { 3 });
                    Framing::Mpeg
                }
                FLAC => {
                    let Some(info) = crate::audio::flac::Info::new(&w.extra) else { return Ok(None) };
                    more.flac = Some(info);
                    format = Format::Flac(w.extra);
                    Framing::Flac
                }
                _ => {
                    let (name, bytes) = own_pcm(w.tag).unwrap_or(("pcm_f64le", 8));
                    format = Format::Pcm(name, w.rate, w.channels);
                    more.piece = bytes as u64 * w.channels as u64 * 1024;
                    Framing::Pieces
                }
            };
            (more.first, len) = (w.first, w.end);
            // (FFmpeg says no bytes a second for MP3 whose bit rate it doesn't know.)
            let second = match head.get(w.first as usize..).and_then(|b| mpeg_row(b, 2).and_then(|r| mpeg(&b[r.1..]))) {
                Some((len, samples, rate, _)) if w.second == 0 => len as f64 * rate as f64 / samples as f64,
                _ => w.second as f64,
            };
            duration = match more.flac.as_ref().and_then(|i| i.samples.map(|n| n as f64 / i.rate as f64)) {
                None => Some((w.end - w.first) as f64 / second).filter(|d| d.is_finite()),
                d => d,
            };
            (Container::Bare, framing)
        } else if let Some((at, rate)) = bare_ac3(&head) {
            duration = Some((len - at as u64) as f64 / rate);
            (Container::Bare, Framing::Ac3)
        } else if let Some((_, n, ..)) = adts(&head)
            && head.get(n..).is_some_and(|b| b.is_empty() || adts(b).is_some())
        {
            (Container::Bare, Framing::Adts)
        } else if let Some((at, info, head)) = flac_start(&mut f, &head)? {
            // Windows gives its sound a wrong time after a seek.
            (more.first, more.flac) = (at, Some(info));
            duration = info.samples.map(|n| n as f64 / info.rate as f64);
            format = Format::Flac(head);
            (Container::Bare, Framing::Flac)
        // (Opus is read by GStreamer on Linux.)
        } else if head.starts_with(b"OggS") && (cfg!(windows) || !head.windows(8).any(|w| w == b"OpusHead")) && let Some(o) = super::ogg::Ogg::open(&mut f, len)? {
            more.first = o.start().0;
            duration = Some(o.duration());
            format = ogg_format(o.headers());
            more.ogg = Some(Box::new(o));
            (Container::Ogg, Framing::Pieces)
        } else if let Some((m, secs)) = mp3_start(&mut f, len)? {
            // The systems don't know what the encoder put in front, or not after a seek.
            (more, duration) = (m, secs);
            format = Format::Mpeg(3);
            (Container::Bare, Framing::Mpeg)
        } else if strange(&head) && let Some((at, rate)) = cut_start(&head, |b| adts(b).map(|h| (h.1, 1024, h.3))) {
            duration = Some((len - at as u64) as f64 / rate);
            (Container::Bare, Framing::Adts)
        } else if strange(&head) && mpeg(&head).is_none()
            && let Some((at, rate)) = cut_start(&head, |b| mpeg(b).map(|h| (h.0, h.1, h.2)))
            && let Some(h) = mpeg(&head[at..])
        {
            // The systems' readers take the first bytes for a frame of another kind, and
            // GStreamer gives up over it.
            format = Format::Mpeg(h.3);
            duration = Some((len - at as u64) as f64 / rate);
            (Container::Bare, Framing::Mpeg)
        } else {
            return Ok(None);
        };
        let (mut zero, mut pictures) = ((None, 0.0), None);
        if let (Some(lead), Some(rate)) = (more.lead, more.rate) {
            zero.1 = -(lead as f64) / rate as f64;
        }
        if let Some(o) = &more.ogg {
            zero.1 = o.start().1;
        }
        if !matches!(container, Container::Avi { .. } | Container::Wav | Container::Bare | Container::Ogg) {
            let Some(s) = super::start::start(path) else { return Ok(None) };
            let Some(a) = s.audio else { return Ok(None) };
            if !matches!(container, Container::Flv) {
                more = More::stream(path);
            }
            zero.1 = a;
            pictures = s.video;
            duration = s.video_last.into_iter().chain(s.audio_last).reduce(f64::max);
        }
        if more.piece == 0 {
            more.piece = 1 << 14;
        }
        let sound_only = matches!(container, Container::Wav | Container::Bare | Container::Ogg) && more.ogg.as_ref().is_none_or(|o| o.alone);
        let mut s = Frames { f, len, container, framing, format, duration, buf: Vec::new(), marks: VecDeque::new(), places: VecDeque::new(), time: 0.0, began: (0, 0, 0), packet: [0; 188], started: false, zero, held: VecDeque::new(), fresh: false, lost: 0, stamped: false, sound_only, more };
        s.rewind()?;
        // (An AVI may call MP2 MP3, as one copied from an MP4 does.)
        if let (Container::Avi { .. }, Format::Mpeg(_)) = (&s.container, &s.format)
            && let Some((b, _)) = s.next()?
        {
            s.format = mpeg(&b).map_or(s.format, |h| Format::Mpeg(h.3));
            s.rewind()?;
        }
        match framing {
            Framing::Ac3 | Framing::Mpeg | Framing::Flac | Framing::Stamped | Framing::Opus => {}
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
        if s.more.vorbis.is_some() && avi_video(&mut s.f).is_none() {
            s.rewind()?;
            while s.next()?.is_some() {}
            s.duration = s.more.vorbis.as_ref().and_then(|v| Some(v.2? as f64 / v.1 as f64));
            s.sound_only = true;
        }
        s.rewind()?;
        // Sound alone: the last stamp may have seconds of it behind.
        if matches!(s.container, Container::Ts { .. } | Container::Ps { .. }) && matches!(s.framing, Framing::Ac3 | Framing::Adts) && pictures.is_none()
            && let Some(last) = s.duration
        {
            s.seek(last)?;
            while s.next()?.is_some() {}
            s.duration = Some(s.time.max(last));
            s.sound_only = true;
            s.rewind()?;
        }
        Ok(Some(s))
    }

    /// To the first frame.
    fn rewind(&mut self) -> Result<()> {
        let mut at = self.more.first;
        if let Container::Flv = self.container {
            let mut h = [0; 9];
            self.f.seek(SeekFrom::Start(0))?;
            self.f.read_exact(&mut h)?;
            at = u32::from_be_bytes([h[5], h[6], h[7], h[8]]) as u64 + 4;
        }
        self.go(at)?;
        self.time = self.zero.1;
        self.fresh = matches!(self.container, Container::Ts { .. } | Container::Ps { .. } | Container::Avi { .. }) && !matches!(self.framing, Framing::Stamped | Framing::Pieces);
        Ok(())
    }

    fn go(&mut self, at: u64) -> Result<()> {
        self.f.seek(SeekFrom::Start(at))?;
        self.buf.clear();
        self.marks.clear();
        self.places.clear();
        self.held.clear();
        (self.fresh, self.lost, self.stamped) = (false, 0, false);
        self.started = false;
        self.more.before = None;
        if let Some(o) = &mut self.more.ogg {
            o.reset();
        }
        if let Some(v) = &mut self.more.vorbis {
            v.0.reset();
            v.2 = None;
        }
        match &mut self.container {
            Container::Ts { counter, .. } => *counter = None,
            Container::Avi { count, .. } => *count = 0,
            _ => {}
        }
        Ok(())
    }

    /// What is read next, from `size` bytes before here in the file, plays from the 90 kHz
    /// time `stamp`.
    fn mark(&mut self, stamp: Option<i64>, size: usize) -> Result<()> {
        let Some(stamp) = stamp else { return Ok(()) };
        let place = self.f.stream_position()? - size as u64;
        self.places.push_back(place);
        let zero = *self.zero.0.get_or_insert(stamp);
        // A minute before the first stamp is still before it.
        let early = 60 * CLOCK;
        let t = (stamp - zero + early).rem_euclid(WRAP) - early;
        self.runs_on(zero + t);
        #[cfg(all(any(windows, target_os = "linux"), feature = "worker"))]
        let t = t + self.more.restarts.as_ref().map_or(0, |r| if matches!(self.format, Format::Video(_)) { r.pictures_at(place) } else { r.sound(place, 0) });
        let secs = t as f64 / CLOCK as f64;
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
                    // A packet sent twice. (Where streams were joined, another one may have
                    // the same number.)
                    let c = p[3] & 15;
                    if counter == Some(c) && p == self.packet {
                        continue;
                    }
                    self.packet.copy_from_slice(p);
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
                    if let Some((len, sets)) = &self.more.avc {
                        if h[0] & 0x1F != 9 || !(5..=MOST << 5).contains(&size) {
                            self.f.seek_relative(size as i64 + 4)?;
                            continue;
                        }
                        let mut d = vec![0; size + 4];
                        if !read(&mut self.f, &mut d)? {
                            return Ok(false);
                        }
                        d.truncate(size);
                        let Some((t, key)) = flv_picture(&[&h[..], &d[..5]].concat()) else { continue };
                        let data = crate::avc::packet_as_stream(&d[5..], *len, sets, key);
                        if data.is_empty() {
                            continue;
                        }
                        self.zero.0.get_or_insert(t);
                        self.marks.push_back((self.buf.len(), self.flv_secs(t)));
                        self.buf.extend_from_slice(&data);
                        return Ok(true);
                    }
                    if h[0] & 0x1F != 8 || !(3..=MOST).contains(&size) {
                        self.f.seek_relative(size as i64 + 4)?;
                        continue;
                    }
                    let mut d = vec![0; size + 4];
                    if !read(&mut self.f, &mut d)? {
                        return Ok(false);
                    }
                    d.truncate(size);
                    // Another format: the system's.
                    let Some((format, at)) = flv_sound(&d) else { return Ok(false) };
                    if let Some(format) = format {
                        self.format = format;
                        self.more.told = true;
                    }
                    if at == 0 || !self.more.told || at >= size {
                        continue;
                    }
                    let zero = *self.zero.0.get_or_insert(ms);
                    self.marks.push_back((self.buf.len(), self.zero.1 + (ms - zero) as f64 / 1000.0));
                    self.buf.extend_from_slice(&d[at..]);
                    return Ok(true);
                }
                Container::Avi { stream, count, frame } => {
                    let pictures = matches!(self.format, Format::Video(_));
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
                    if h[..2] != stream || !(if pictures { matches!(&h[2..4], b"dc" | b"db") } else { &h[2..4] == b"wb" }) || size > MOST << if pictures { 5 } else { 0 } {
                        self.f.seek_relative(padded)?;
                        continue;
                    }
                    if pictures {
                        self.container = Container::Avi { stream, count: count.saturating_add(1), frame };
                        // The picture before is shown for longer.
                        if size == 0 {
                            continue;
                        }
                        self.marks.push_back((self.buf.len(), if count == 0 { self.more.begin } else { count as f64 * frame }));
                    } else if frame > 0.0 {
                        // (avidec.c, get_duration: each one counts, and most of them may be empty.)
                        let counts = if self.more.align > 0 { (size as u32).div_ceil(self.more.align) } else { 1 };
                        self.container = Container::Avi { stream, count: count.saturating_add(counts), frame };
                        if size == 0 {
                            continue;
                        }
                        self.marks.push_back((self.buf.len(), count as f64 * frame));
                    }
                    let at = self.buf.len();
                    self.buf.resize(at + size, 0);
                    if !read(&mut self.f, &mut self.buf[at..])? {
                        self.buf.truncate(at);
                        return Ok(false);
                    }
                    self.f.seek_relative((size & 1) as i64)?;
                    if let Some((len, sets)) = &self.more.avc {
                        let data = crate::avc::packet_as_stream(&self.buf.split_off(at), *len, &[], false);
                        if super::cut::h264_key(&data) {
                            self.buf.extend_from_slice(sets);
                        }
                        self.buf.extend_from_slice(&data);
                    }
                    if let Some((sizes, rate, next)) = &mut self.more.vorbis {
                        // The first only starts the decoder.
                        let samples = sizes.packet(&self.buf[at..]) as i64;
                        let from = next.unwrap_or(-samples);
                        *next = Some(from + samples);
                        self.marks.push_back((at, from as f64 / *rate as f64));
                    }
                    return Ok(true);
                }
                Container::Wav => {
                    let mut last = [0u8; 6];
                    while last != BURST {
                        last.rotate_left(1);
                        if !read(&mut self.f, &mut last[5..])? {
                            return Ok(false);
                        }
                    }
                    // Its length in bits, then the frame.
                    let mut bits = [0; 2];
                    if !read(&mut self.f, &mut bits)? {
                        return Ok(false);
                    }
                    let size = (u16::from_le_bytes(bits) as usize).div_ceil(8);
                    let mut d = vec![0; size.next_multiple_of(2)];
                    if !read(&mut self.f, &mut d)? {
                        return Ok(false);
                    }
                    d.as_chunks_mut::<2>().0.iter_mut().for_each(|w| w.swap(0, 1));
                    self.buf.extend_from_slice(&d[..size]);
                    return Ok(true);
                }
                Container::Ogg => {
                    let Some(o) = &mut self.more.ogg else { return Ok(false) };
                    let Some(all) = o.read(&mut self.f)? else { return Ok(false) };
                    if all.is_empty() {
                        continue;
                    }
                    for (packet, at) in all {
                        self.marks.push_back((self.buf.len(), at));
                        self.buf.extend_from_slice(&packet);
                    }
                    return Ok(true);
                }
                Container::Bare => {
                    // (Notes may follow a WAV's sound.)
                    let at = self.f.stream_position()?;
                    if let Format::Pcm(name, rate, channels) = self.format
                        && let Some(p) = crate::audio::pcm::Pcm::new(name, rate, channels)
                    {
                        self.marks.push_back((self.buf.len(), (at - self.more.first) as f64 / p.frame() as f64 / rate as f64));
                    }
                    // (Whole samples: none has more channels than divide this.)
                    let n = (&mut self.f).take(self.len.saturating_sub(at).min(self.more.piece)).read_to_end(&mut self.buf)?;
                    return Ok(n > 0);
                }
            }
        }
    }

    /// The next piece of an MPEG stream's pictures as the container has it, with its times on
    /// MPEG's clock, or an AVI's next picture with its number. For [`super::mpeg_video`].
    #[cfg(feature = "worker")]
    pub fn pes(&mut self) -> Result<Option<Pes>> {
        match self.container {
            Container::Ts { size, sync, pid, .. } => {
                let (mut out, mut begun) = (Pes::default(), false);
                let mut p = [0u8; 192];
                loop {
                    if !read(&mut self.f, &mut p[..size])? {
                        return Ok(begun.then_some(out));
                    }
                    if p[sync] != 0x47 {
                        if !self.step_in(size, sync)? {
                            return Ok(begun.then_some(out));
                        }
                        continue;
                    }
                    let p = &p[sync..sync + 188];
                    if (p[1] as u16 & 0x1F) << 8 | p[2] as u16 != pid || p[3] & 0x10 == 0 {
                        continue;
                    }
                    let Container::Ts { counter, .. } = &mut self.container else { return Ok(None) };
                    let c = p[3] & 15;
                    if *counter == Some(c) && p == self.packet {
                        continue;
                    }
                    let Some(data) = p.get(if p[3] & 0x20 != 0 { 5 + p[4] as usize } else { 4 }..) else {
                        *counter = Some(c);
                        continue;
                    };
                    let starts = p[1] & 0x40 != 0;
                    let place = self.f.stream_position()? - size as u64;
                    // The next one, or too much: this packet is read again.
                    if !out.data.is_empty() && (starts || out.data.len() + data.len() > LONG) {
                        self.f.seek_relative(-(size as i64))?;
                        self.started = !starts;
                        return Ok(Some(out));
                    }
                    *counter = Some(c);
                    self.packet.copy_from_slice(p);
                    if starts {
                        let Some((at, pts)) = pes_header(data).filter(|_| data.starts_with(&[0, 0, 1])) else { continue };
                        (out.pts, out.dts) = (self.ticks(pts), self.ticks(pes_dts(data)));
                        out.place = place;
                        out.data.extend_from_slice(data.get(at..).unwrap_or_default());
                        (self.started, begun) = (true, true);
                    } else if self.started {
                        if !begun {
                            out.place = place;
                        }
                        out.data.extend_from_slice(data);
                        begun = true;
                    }
                }
            }
            Container::Ps { id, .. } => loop {
                let Some(pes) = next_pes(&mut self.f)? else { return Ok(None) };
                if pes[3] != id {
                    continue;
                }
                let Some((at, pts)) = pes_header(&pes) else { continue };
                let data = pes.get(at..).unwrap_or_default().to_vec();
                let place = self.f.stream_position()? - pes.len() as u64;
                return Ok(Some(Pes { place, data, pts: self.ticks(pts), dts: self.ticks(pes_dts(&pes)) }));
            },
            Container::Avi { .. } => {
                if !self.fill()? {
                    return Ok(None);
                }
                let Container::Avi { count, .. } = self.container else { return Ok(None) };
                self.marks.clear();
                Ok(Some(Pes { place: 0, data: std::mem::take(&mut self.buf), pts: None, dts: Some(count as i64 - 1) }))
            }
            _ => Ok(None),
        }
    }

    /// A stamp without the clock's starting again, which it does every 26 hours.
    #[cfg(feature = "worker")]
    fn ticks(&mut self, stamp: Option<i64>) -> Option<i64> {
        let stamp = stamp?;
        let zero = *self.zero.0.get_or_insert(stamp);
        let early = 60 * CLOCK;
        let t = zero + (stamp - zero + early).rem_euclid(WRAP) - early;
        self.runs_on(t);
        Some(t)
    }

    /// What is added to the times of the `n`th picture that came out with the piece at `place`,
    /// when the stream's clock started again before it.
    #[cfg(feature = "worker")]
    pub fn added(&self, place: u64, n: usize) -> i64 {
        self.more.restarts.as_ref().map_or(0, |r| r.picture(place, n))
    }

    /// The same for the `n`th frame of sound since the piece at `place` began.
    #[allow(unused_variables)]
    fn sound_added(&self, place: u64, n: usize) -> i64 {
        #[cfg(all(any(windows, target_os = "linux"), feature = "worker"))]
        if let Some(r) = self.more.restarts.as_ref().filter(|_| !matches!(self.format, Format::Video(_))) {
            return r.sound(place, n);
        }
        0
    }

    /// Looks through a file whose clock turns out to start again, when that wasn't known.
    #[allow(unused_variables)]
    fn runs_on(&mut self, t: i64) {
        #[cfg(all(any(windows, target_os = "linux"), feature = "worker"))]
        if let Some(before) = self.more.before.replace(t)
            && self.more.restarts.is_none()
            && !(-CLOCK..10 * CLOCK).contains(&(t - before))
        {
            self.more.restarts = super::clock::restarts(&self.more.path, true);
        }
    }

    /// Seconds from the start of the file for one of [`Frames::pes`]'s times.
    #[cfg(feature = "worker")]
    pub fn secs_of(&self, ticks: i64) -> f64 {
        self.zero.1 + (ticks - self.zero.0.unwrap_or(ticks)) as f64 / CLOCK as f64
    }

    /// The stream has no stamps: its times are counted from 0.
    #[cfg(feature = "worker")]
    pub fn untimed(&mut self) {
        self.zero.0.get_or_insert(0);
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
        if std::mem::take(&mut self.fresh) {
            self.first_frames()?;
        }
        match self.held.pop_front() {
            Some(f) => Ok(Some(f)),
            None => self.read_frame(),
        }
    }

    /// The frames a stream that starts in the middle of one begins with: what cut it took the
    /// rest of that one for whole frames, and gave them the first stamps. Once those that follow
    /// agree with each other they are right, also for the frames before.
    fn first_frames(&mut self) -> Result<()> {
        const AGREE: usize = 3;
        // When each would be due if the first stamp were right, and how much later the last stamp is.
        let (mut due, mut next, mut off, mut agreed) = (Vec::new(), None, 0.0, 0);
        let (mut lost, mut stamped) = (None, false);
        while self.held.len() < 64 && agreed < AGREE {
            self.stamped = false;
            let Some(f) = self.read_frame()? else {
                agreed = AGREE.min(agreed * AGREE);
                break;
            };
            stamped |= self.stamped;
            let at = next.unwrap_or(f.1);
            next = Some(at + self.time - f.1);
            if self.stamped && !due.is_empty() {
                let now = f.1 - at;
                agreed = if agreed > 0 && (now - off).abs() < 0.0015 { agreed + 1 } else { 1 };
                off = now;
            }
            due.push(at);
            self.held.push_back(f);
            // (Nothing is missing on the way.)
            if *lost.get_or_insert(self.lost) != self.lost || self.lost == 0 {
                agreed = 0;
                break;
            }
        }
        self.stamped = stamped;
        if agreed == AGREE && off.abs() < 1.0 {
            self.held.iter_mut().zip(due).for_each(|(f, at)| f.1 = at + off);
            // (Those from before the beginning have no place in it.)
            let zero = self.zero.1;
            self.held.retain(|f| f.1 > zero - 1e-4);
        }
        Ok(())
    }

    /// The pictures begin `secs` before the first stamp: the file begins there, unless sound says
    /// when it does.
    pub fn begin_before(&mut self, path: &Path, secs: f64) -> bool {
        let alone = secs > 1e-4 && sound_codec(path).is_none();
        if alone {
            self.zero.1 += secs;
        }
        alone
    }

    /// Whether the time [`Frames::next`] gave is the file's: what comes before the first stamp,
    /// as where a recording was cut, has none.
    pub fn stamped(&self) -> bool {
        self.stamped
    }

    fn read_frame(&mut self) -> Result<Option<(Vec<u8>, f64)>> {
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
                        self.stamped = true;
                        if let Some(place) = self.places.pop_front() {
                            self.began = (place, 0, self.sound_added(place, 0));
                        }
                    }
                    let later = self.sound_added(self.began.0, self.began.1) - self.began.2;
                    self.began.1 += 1;
                    if let Some(info) = &self.more.flac
                        && let Some(h) = crate::audio::flac::header(&self.buf[skip..], info)
                    {
                        self.time = h.at as f64 / info.rate as f64;
                    }
                    let end = skip + len;
                    let mut frame = (self.buf[skip + head..end.min(self.buf.len())].to_vec(), self.time + later as f64 / CLOCK as f64);
                    // The rest of a frame that is cut off.
                    frame.0.resize(len - head, 0);
                    self.time += secs;
                    self.drop_front(end.min(self.buf.len()));
                    return Ok(Some(frame));
                }
                Found::Nothing => {
                    skip += 1;
                    self.lost += 1;
                }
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
            Framing::Opus => match opus_unit(b) {
                Some((head, len)) => match b.get(head..len) {
                    Some(d) => Found::Frame { head, len, secs: crate::mux::ogg::opus_packet_samples(d).unwrap_or(0) as f64 / 48000.0 },
                    None if ended => Found::Nothing,
                    None => Found::More,
                },
                None if b.len() < 2 && !ended => Found::More,
                None if ended || b[0] != 0x7F || b[1] & 0xE0 != 0xE0 => Found::Nothing,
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
            Framing::Mpeg => {
                let Some((len, samples, rate, layer)) = mpeg(b) else { return if b.len() >= 4 || ended { Found::Nothing } else { Found::More } };
                match b.get(len..) {
                    // (What follows the last one may be notes on the file.)
                    Some(n) if n.len() >= 4 && !(n.starts_with(b"TAG") || n.starts_with(b"APET") || n.starts_with(b"LYRI")) && mpeg(n).is_none_or(|m| (m.2, m.3) != (rate, layer)) => Found::Nothing,
                    Some(n) if n.len() < 4 && !ended => Found::More,
                    Some(_) => Found::Frame { head: 0, len, secs: samples as f64 / rate as f64 },
                    None if ended => Found::Frame { head: 0, len, secs: samples as f64 / rate as f64 },
                    None => Found::More,
                }
            }
            Framing::Flac => {
                let Some(info) = &self.more.flac else { return Found::Nothing };
                let Some(h) = crate::audio::flac::header(b, info) else { return if b.len() >= 16 || ended { Found::Nothing } else { Found::More } };
                let same = |n: &crate::audio::flac::Header| (n.rate, n.channels, n.bits) == (h.rate, h.channels, h.bits) && n.at > h.at;
                // Only the next one says how long it is.
                match (h.len..if ended { b.len() } else { b.len().saturating_sub(15) }).find(|i| b[*i] == 0xFF && crate::audio::flac::header(&b[*i..], info).is_some_and(|n| same(&n))) {
                    Some(len) => Found::Frame { head: 0, len, secs: h.samples as f64 / h.rate as f64 },
                    None if ended => Found::Frame { head: 0, len: b.len(), secs: h.samples as f64 / h.rate as f64 },
                    None if b.len() > MOST << 2 => Found::Nothing,
                    None => Found::More,
                }
            }
            Framing::Ac3 => {
                let Some((mut len, samples, rate, _)) = ac3(b) else { return if b.len() >= 6 || ended { Found::Nothing } else { Found::More } };
                // With the dependent frames after it.
                loop {
                    match b.get(len..) {
                        // A recording cut off in a frame: the decoder makes what it can of it,
                        // as FFmpeg's does.
                        None if ended => return Found::Frame { head: 0, len: b.len(), secs: 0.0 },
                        None => return Found::More,
                        Some(n) if n.len() < 6 && !ended => return Found::More,
                        Some(n) => match ac3(n) {
                            Some((more, _, _, true)) => {
                                len += more;
                                if ended {
                                    len = len.min(b.len());
                                }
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
        if let (Container::Bare, Format::Pcm(_, rate, _)) = (&self.container, &self.format) {
            let at = (to * *rate as f64 / 1024.0) as u64 * self.more.piece + self.more.first;
            return self.go(at.min(self.len));
        }
        if matches!(self.container, Container::Ts { .. } | Container::Ps { .. }) {
            let at = self.place_of(to)?;
            if at == 0 { self.rewind()? } else { self.go(at)? }
        }
        if let Some(o) = &mut self.more.ogg {
            o.seek(&mut self.f, to)?;
        } else if self.more.flac.is_some() {
            let (mut lo, mut hi) = (self.more.first, self.len);
            while hi.saturating_sub(lo) > 1 << 18 {
                let mid = lo + (hi - lo) / 2;
                self.go(mid)?;
                match self.next()? {
                    Some((_, t)) if t <= to => lo = mid,
                    _ => hi = mid,
                }
            }
            self.go(lo)?;
        }
        // The rest by reading.
        while let Some(f) = self.next()? {
            if f.1 >= to {
                self.held.push_front(f);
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
        while hi.saturating_sub(lo) > 1 << 18 {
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
        if let Container::Avi { .. } = self.container {
            return self.seek_avi_key(secs);
        }
        if let Container::Flv = self.container {
            return self.seek_flv_key(secs);
        }
        if secs <= self.zero.1 {
            return Ok(());
        }
        let end = self.place_of(secs)?;
        let (mut from, mut back) = (end, 1 << 20);
        loop {
            if from == 0 { self.rewind()? } else { self.go(from)? }
            let (mut key, mut first) = (None, true);
            // Key frames whose own time isn't said, and how many pieces have come since.
            let mut unsure = VecDeque::new();
            // Until well after it: pictures are not stored in the order they are shown in.
            while let (Some(place), Some((b, t))) = (self.place()?, self.next()?) {
                if t <= secs {
                    unsure.iter_mut().for_each(|u: &mut (u64, usize)| u.1 += 1);
                    while let Some(u) = unsure.pop_front_if(|u| u.1 > 16) {
                        key = Some(u.0);
                    }
                    if video(&b).is_some() {
                        // (A file cut at a key frame may say no time for it: its place is that of the
                        // next, and it stands before that.)
                        let place = if first && from == 0 { 0 } else { place };
                        if begins_with_key(&b) {
                            key = Some(place);
                            unsure.clear();
                        } else {
                            unsure.push_back((place, 0));
                        }
                    }
                }
                first = false;
                if t > secs + 1.0 || (place > end && key.is_none() && from > 0 && t > secs) {
                    break;
                }
            }
            match key {
                Some(at) if at > 0 => return self.go(at),
                _ if from == 0 => return self.rewind(),
                _ => from = from.saturating_sub(back),
            }
            back *= 2;
        }
    }

    /// [`Frames::seek_key`] in an AVI: the chunks' headers are read up to the place.
    fn seek_avi_key(&mut self, secs: f64) -> Result<()> {
        let Container::Avi { stream, frame, .. } = self.container else { return Ok(()) };
        let (mut key, mut at, mut count) = ((0, 0), 12, 0u32);
        let mut h = [0u8; 12];
        while count as f64 * frame <= secs + 1e-6 {
            self.f.seek(SeekFrom::Start(at))?;
            if !read(&mut self.f, &mut h[..8])? {
                break;
            }
            let size = u32::from_le_bytes([h[4], h[5], h[6], h[7]]) as u64;
            if matches!(&h[..4], b"RIFF" | b"LIST") {
                if !read(&mut self.f, &mut h[8..])? {
                    break;
                }
                if matches!(&h[8..], b"AVI " | b"AVIX" | b"movi" | b"rec ") {
                    at += 12;
                    continue;
                }
            } else if h[..2] == stream && matches!(&h[2..4], b"dc" | b"db") {
                let mut start = Vec::new();
                let limit = if self.more.avc.is_some() { size.min(MOST as u64 * 32) } else { size.min(1 << 12) };
                (&mut self.f).take(limit).read_to_end(&mut start)?;
                if let Some((len, _)) = &self.more.avc {
                    start = crate::avc::packet_as_stream(&start, *len, &[], false);
                }
                // (0xB3 starts an MPEG sequence, and a picture of type 1 is an I-picture.)
                let mpeg = matches!(self.format, Format::Video("mpeg1video" | "mpeg2video"));
                let mpeg4 = matches!(self.format, Format::Video("mpeg4"));
                if if mpeg4 { start.windows(5).any(|w| w[..4] == [0, 0, 1, 0xB6] && w[4] >> 6 == 0) } else if mpeg { start.windows(6).any(|w| w[..3] == [0, 0, 1] && (w[3] == 0xB3 || w[3] == 0 && w[5] >> 3 & 7 == 1)) } else { super::cut::h264_key(&start) } {
                    key = (at, count);
                }
                count = count.saturating_add(1);
            }
            at += 8 + size + (size & 1);
        }
        self.go(key.0)?;
        if let Container::Avi { count, .. } = &mut self.container {
            *count = key.1;
        }
        Ok(())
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

/// See [`Frames::pes`].
#[cfg(feature = "worker")]
#[derive(Default)]
pub struct Pes {
    /// Where in the file it stands.
    pub place: u64,
    pub data: Vec<u8>,
    pub pts: Option<i64>,
    pub dts: Option<i64>,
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
        return ts_sound(&mut f, size, sync).map(|s| s.0.into());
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
        let mut at = u32::from_be_bytes(head.get(5..9)?.try_into().ok()?) as u64 + 4;
        while at < PROBE {
            let mut h = [0u8; 12];
            f.seek(SeekFrom::Start(at)).ok()?;
            f.read_exact(&mut h).ok()?;
            if h[0] & 0x1F == 8 {
                if h[11] >> 4 == 9 {
                    let mut tag = [0u8; 4];
                    f.read_exact(&mut tag).ok()?;
                    return Some(match &tag {
                        b"mp4a" => "aac".into(),
                        b"Opus" => "opus".into(),
                        b".mp3" => "mp3".into(),
                        b"fLaC" => "flac".into(),
                        b"ac-3" => "ac3".into(),
                        b"ec-3" => "eac3".into(),
                        t => String::from_utf8_lossy(t).into_owned(),
                    });
                }
                let plain = if h[11] & 2 != 0 { "pcm_s16le" } else { "pcm_u8" };
                return Some([plain, "adpcm_swf", "mp3", plain, "nellymoser", "nellymoser", "nellymoser", "pcm_alaw", "pcm_mulaw", "unknown", "aac", "speex", "unknown", "unknown", "mp3", "unknown"][(h[11] >> 4) as usize].into());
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
            EAC3 => "eac3".into(),
            t if own_pcm(t).is_some() => own_pcm(t).map_or("pcm", |p| p.0).into(),
            0x2001 => "dts".into(),
            FLAC => "flac".into(),
            VORBIS | 0x674F..=0x6771 => "vorbis".into(),
            tag => format!("0x{tag:04x}"),
        });
    }
    if wav_ac3(&head).is_some() {
        return Some("ac3".into());
    }
    if let Some((at, _)) = bare_ac3(&head) {
        return Some(if head[at + 5] >> 3 > 10 { "eac3".into() } else { "ac3".into() });
    }
    match Frames::open(path).ok()??.format {
        Format::Mpeg(layer) => Some(format!("mp{layer}")),
        _ => None,
    }
}

/// Where the key frames of an MPEG transport or program stream are, looked up when asked for:
/// the systems' readers may land between them, and give broken pictures up to the next.
#[cfg(any(target_os = "linux", test))]
#[derive(Default)]
pub struct Keys(Option<Option<Box<Frames>>>);

#[cfg(any(target_os = "linux", test))]
impl Keys {
    /// The time of the last key frame at or before `secs` (or a little earlier), `secs` itself
    /// for other files.
    pub fn before(&mut self, path: &Path, secs: f64) -> f64 {
        let frames = self.0.get_or_insert_with(|| Frames::open_video(path).ok().flatten().map(Box::new));
        let key = frames.as_mut().and_then(|f| {
            f.seek(secs).ok()?;
            f.next().ok()?.map(|k| k.1)
        });
        key.map_or(secs, |k| k.min(secs))
    }
}

/// The start of the pictures of a file only the system reads, as far as it says what they are.
#[derive(Default)]
pub struct VideoStart {
    /// FFmpeg's name for the codec.
    pub codec: &'static str,
    /// What an AVI calls it.
    pub tag: String,
    /// The decoder's settings, where the container keeps them apart.
    pub extradata: Vec<u8>,
    /// The first picture.
    pub first: Vec<u8>,
    /// The shape of a pixel, when the container has it.
    pub sar: Option<(i64, i64)>,
}

/// The first pictures of an MPEG transport or program stream, FLV, AVI or ASF file.
pub fn video_start(path: &Path) -> Option<VideoStart> {
    let mut f = BufReader::with_capacity(1 << 16, File::open(path).ok()?);
    let mut head = Vec::new();
    (&mut f).take(1 << 20).read_to_end(&mut head).ok()?;
    if head.starts_with(b"FLV\x01") {
        let mut at = u32::from_be_bytes(head.get(5..9)?.try_into().ok()?) as usize + 4;
        loop {
            let h = head.get(at..at + 16)?;
            let size = u32::from_be_bytes([0, h[1], h[2], h[3]]) as usize;
            // AVC's settings
            if h[0] & 0x1F == 9 && h[11] & 15 == 7 && h[12] == 0 {
                return Some(VideoStart { codec: "h264", tag: String::new(), extradata: head.get(at + 16..at + 11 + size)?.to_vec(), first: Vec::new(), sar: None });
            }
            at += 15 + size;
        }
    }
    if head.starts_with(b"RIFF") && head.get(8..12) == Some(b"AVI ") {
        return avi_video(&mut f).map(|v| v.0);
    }
    if head.starts_with(&[0x30, 0x26, 0xB2, 0x75, 0x8E, 0x66, 0xCF, 0x11]) {
        return Some(VideoStart { codec: "", tag: String::new(), extradata: Vec::new(), first: Vec::new(), sar: asf_aspect(&head) });
    }
    let mut s = Frames::open_video(path).ok()??;
    let Format::Video(codec) = s.format else { return None };
    loop {
        let (b, _) = s.next().ok()??;
        if video(&b).is_some() {
            return Some(VideoStart { codec, tag: String::new(), extradata: Vec::new(), first: b, sar: None });
        }
    }
}

/// Of an FLV's piece of sound: what it is, when the piece says so, and where its data begins, 0
/// for one without any (flv_read_packet). `None` for sound that is not decoded here.
fn flv_sound(d: &[u8]) -> Option<(Option<Format>, usize)> {
    let flags = *d.first()?;
    let channels = 1 + (flags & 1) as u16;
    Some(match flags >> 4 {
        0 | 3 => (Some(Format::Pcm(if flags & 2 != 0 { "pcm_s16le" } else { "pcm_u8" }, (44100 << (flags >> 2 & 3)) >> 3, channels)), 1),
        // (14: at 8 kHz.)
        2 | 14 => (Some(Format::Mpeg(3)), 1),
        7 => (Some(Format::Pcm("pcm_alaw", 8000, channels)), 1),
        8 => (Some(Format::Pcm("pcm_mulaw", 8000, channels)), 1),
        10 if *d.get(1)? == 0 => (Some(Format::Aac(d[2..].to_vec())), 0),
        10 => (None, 2),
        // The codec's name in letters.
        9 => {
            let (tag, kind) = (d.get(1..5)?, flags & 15);
            let format = match tag {
                b"mp4a" if kind == 0 => Some(Format::Aac(d[5..].to_vec())),
                b"Opus" if kind == 0 => Some(Format::Opus(d[5..].to_vec())),
                // (With FLAC's own four letters in front and the block's header.)
                b"fLaC" if kind == 0 => Some(Format::Flac(d.get(if d[5..].starts_with(b"fLaC") { 13 } else { 5 }..)?.to_vec())),
                b"mp4a" | b"Opus" | b"fLaC" => None,
                b"ac-3" | b"ec-3" => Some(Format::Ac3),
                b".mp3" => Some(Format::Mpeg(3)),
                _ => return None,
            };
            // (1: sound. The others say what the channels are, or that it is over.)
            (format, if kind == 1 { 5 } else { 0 })
        }
        _ => return None,
    })
}

/// From an FLV tag's header and the 5 bytes after it: when its H.264 picture is shown, in
/// milliseconds, and whether it is a key frame. `None` for anything else.
fn flv_picture(h: &[u8]) -> Option<(i64, bool)> {
    let h: &[u8; 16] = h.get(..16)?.try_into().ok()?;
    let delay = (u32::from_be_bytes([0, h[13], h[14], h[15]]) << 8) as i32 >> 8;
    let ms = i32::from_be_bytes([h[7], h[4], h[5], h[6]]) as i64;
    (h[0] & 0x1F == 9 && h[11] & 15 == 7 && h[12] == 1).then_some((ms + delay as i64, h[11] >> 4 == 1))
}

/// An AVI's video stream: which one it is, how many times (scale, rate) it has in a second and
/// how many pictures.
#[derive(Clone, Copy, Default)]
struct AviStream {
    number: u8,
    rate: (u32, u32),
    count: u32,
}

/// The first video stream of an AVI (avidec.c).
fn avi_video(f: &mut BufReader<File>) -> Option<(VideoStart, AviStream)> {
    let mut at = 12u64;
    let mut info = AviStream::default();
    let (mut n, mut ours) = (0u8, None);
    let mut v = VideoStart { codec: "", tag: String::new(), extradata: Vec::new(), first: Vec::new(), sar: None };
    while at < PROBE {
        let mut h = [0u8; 12];
        f.seek(SeekFrom::Start(at)).ok()?;
        if !read(f, &mut h[..8]).ok()? {
            break;
        }
        let size = u32::from_le_bytes([h[4], h[5], h[6], h[7]]);
        if &h[..4] == b"LIST" {
            if !read(f, &mut h[8..]).ok()? {
                break;
            }
            if matches!(&h[8..], b"hdrl" | b"strl" | b"movi" | b"rec ") {
                at += 12;
                continue;
            }
        }
        let mine = ours.is_some_and(|o| o + 1 == n);
        let picture = ours.is_some_and(|o| h[0] == b'0' + o / 10 && h[1] == b'0' + o % 10 && matches!(&h[2..4], b"dc" | b"db"));
        let mut data = vec![0; if picture || matches!(&h[..4], b"strh" | b"strf" | b"vprp") { (size as usize).min(MOST) } else { 0 }];
        if !read(f, &mut data).ok()? {
            break;
        }
        let le = |at: usize| data.get(at..at + 4).map_or(0, |b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as i64);
        match &h[..4] {
            b"strh" => {
                if ours.is_none() && data.starts_with(b"vids") && n < 100 {
                    ours = Some(n);
                    info = AviStream { number: n, rate: (le(20) as u32, le(24) as u32), count: le(32) as u32 };
                }
                n = n.saturating_add(1);
            }
            b"strf" if mine => {
                v.codec = match data.get(16..20)?.to_ascii_uppercase().as_slice() {
                    b"H264" | b"X264" | b"AVC1" | b"DAVC" | b"VSSH" => "h264",
                    b"HEVC" | b"H265" | b"X265" | b"HVC1" | b"HEV1" => "hevc",
                    b"FMP4" | b"XVID" | b"DIVX" | b"DX50" | b"MP4V" | b"MP4S" | b"M4S2" | b"3IVX" | b"RMP4" => "mpeg4",
                    b"MPG1" | b"MPEG" => "mpeg1video",
                    b"MPG2" => "mpeg2video",
                    _ => "",
                };
                v.tag = data.get(16..20)?.iter().map(|b| *b as char).collect();
                v.extradata = data.get(40..).unwrap_or_default().to_vec();
            }
            b"vprp" if mine && data.len() >= 36 => {
                let (high, wide) = (le(20) & 0xFFFF, le(20) >> 16);
                if high != 0 && wide != 0 && le(24) != 0 && le(28) != 0 {
                    v.sar = Some(crate::demux::ebml::av_reduce(wide * le(28), high * le(24), i32::MAX as i64));
                }
            }
            _ if picture && !data.is_empty() => {
                v.first = data;
                break;
            }
            _ => {}
        }
        at += 8 + size as u64 + (size & 1) as u64;
    }
    ours.map(|_| (v, info))
}

/// Second `at` of an AVI as FFmpeg takes it for the pictures, whose times are whole ticks of the
/// file's clock: the one nearest to it. The same in other files.
#[cfg(feature = "worker")]
pub fn on_avi_tick(path: &Path, at: f64) -> f64 {
    avi_tick(path).map_or(at, |t| (at / t).round() * t)
}

/// What the times of an AVI's pictures are counted in, in seconds. `None` for other files.
#[cfg(feature = "worker")]
pub fn avi_tick(path: &Path) -> Option<f64> {
    let mut f = BufReader::new(File::open(path).ok()?);
    let mut head = [0; 12];
    if !read(&mut f, &mut head).ok()? || &head[..4] != b"RIFF" || &head[8..] != b"AVI " {
        return None;
    }
    let (scale, rate) = avi_video(&mut f)?.1.rate;
    (scale > 0 && rate > 0).then_some(scale as f64 / rate as f64)
}

/// The pixels' shape in an ASF (WMV) header: "AspectRatioX" and "AspectRatioY" in its extended
/// content description or its metadata (asfdec_f.c).
fn asf_aspect(head: &[u8]) -> Option<(i64, i64)> {
    let name = |n: &str| n.encode_utf16().flat_map(u16::to_le_bytes).collect::<Vec<u8>>();
    let all = u64::from_le_bytes(head.get(16..24)?.try_into().ok()?).min(head.len() as u64) as usize;
    let value = |n: &str| {
        let key = name(n);
        let at = head[..all].windows(key.len()).position(|w| w == key)?;
        let after = &head[at + key.len()..all];
        // In the metadata the name's length, the type and the value's length come before the
        // name, else the last two behind it; a number of 16 or 32 bits (types 5 and 3).
        let before = head.get(at.checked_sub(8)?..at)?;
        let len = key.len() as u16 + 2;
        let after = after.strip_prefix(&[0, 0])?;
        let (kind, data) = if before[..2] == len.to_le_bytes() && before[5..] == [0, 0, 0] {
            (before[2], after)
        } else {
            (*after.first()?, after.get(4..)?)
        };
        Some(if kind == 5 { u16::from_le_bytes(data.get(..2)?.try_into().ok()?) as i64 } else { u32::from_le_bytes(data.get(..4)?.try_into().ok()?) as i64 })
    };
    let (x, y) = (value("AspectRatioX")?, value("AspectRatioY")?);
    (x > 0 && y > 0).then(|| crate::demux::ebml::av_reduce(x, y, i32::MAX as i64))
}

/// Whether the first picture that begins in a piece of a stream with a key frame is that one: the
/// piece's time is its then.
fn begins_with_key(b: &[u8]) -> bool {
    let codec = video(b);
    for w in b.windows(6).filter(|w| w[..3] == [0, 0, 1]) {
        match codec {
            Some("h264") => match w[3] & 31 {
                5 | 7 => return true,
                // (Only one with its first block begins here.)
                1 if w[4] & 0x80 != 0 => return false,
                _ => {}
            },
            Some("hevc") => match w[3] >> 1 & 63 {
                16..=23 | 32..=34 => return true,
                0..=9 if w[5] & 0x80 != 0 => return false,
                _ => {}
            },
            Some("mpeg4") => match w[3] {
                0x20..=0x2F | 0xB0 | 0xB5 => return true,
                0xB6 => return false,
                _ => {}
            },
            _ => match w[3] {
                0xB3 => return true,
                0 => return false,
                _ => {}
            },
        }
    }
    true
}

/// An Opus packet in a transport stream: where it starts behind its header, and where it ends
/// (opus/parser.c `parse_opus_ts_header`).
fn opus_unit(b: &[u8]) -> Option<(usize, usize)> {
    if *b.first()? != 0x7F || b.get(1)? & 0xE0 != 0xE0 {
        return None;
    }
    let (flags, mut at, mut len) = (b[1], 2, 0);
    loop {
        let n = *b.get(at)?;
        at += 1;
        len += n as usize;
        if n != 0xFF {
            break;
        }
    }
    at += 2 * (flags >> 4 & 1) as usize + 2 * (flags >> 3 & 1) as usize;
    if flags & 4 != 0 {
        at += 1 + *b.get(at)? as usize;
    }
    Some((at, at + len))
}

/// The header of Opus in a transport stream, from the channels its tables say
/// (mpegts.c `ff_parse_mpeg2_descriptor`).
fn opus_head(channels: u8) -> Option<Vec<u8>> {
    const STREAMS: [[u8; 2]; 9] = [[1, 1], [1, 0], [1, 1], [2, 1], [2, 2], [3, 2], [4, 2], [4, 3], [5, 3]];
    const ORDER: [&[u8]; 8] = [&[0], &[0, 1], &[0, 2, 1], &[0, 1, 2, 3], &[0, 4, 1, 2, 3], &[0, 4, 1, 2, 3, 5], &[0, 4, 1, 2, 3, 5, 6], &[0, 6, 1, 2, 3, 4, 5, 7]];
    let streams = STREAMS.get(channels as usize)?;
    // (0: two that have nothing to do with each other.)
    let n = if channels == 0 { 2 } else { channels };
    let family = match channels { 0 => 255, 1 | 2 => 0, _ => 1 };
    let mut h = [&b"OpusHead\x01"[..], &[n, 0, 0], &48000u32.to_le_bytes(), &[0, 0, family]].concat();
    if family != 0 {
        h.extend(streams);
        h.extend(ORDER[n as usize - 1]);
    }
    Some(h)
}

/// From a transport stream's tables: the type of the first sound stream of its first program, its
/// number, and Opus' channels.
fn ts_sound(f: &mut impl Read, size: usize, sync: usize) -> Option<(&'static str, u16, u8)> {
    let t = ts_pmt(f, size, sync)?;
    let mut i = 12 + ((*t.get(10)? as usize & 15) << 8 | *t.get(11)? as usize);
    while let Some(e) = t.get(i..i + 5) {
        let n = (e[3] as usize & 15) << 8 | e[4] as usize;
        let more = t.get(i + 5..i + 5 + n).unwrap_or_default();
        i += 5 + n;
        let mut channels = 2;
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
                let mut j = 0;
                let mut found = None;
                while let Some(d) = more.get(j..j + 2) {
                    let body = more.get(j + 2..j + 2 + d[1] as usize).unwrap_or_default();
                    found = match (d[0], body) {
                        (0x6A, _) | (5, b"AC-3") => Some("ac3"),
                        (0x7A, _) | (5, b"EAC3") => Some("eac3"),
                        (0x7B, _) | (5, b"DTS1" | b"DTS2" | b"DTS3") => Some("dts"),
                        (5, b"Opus") => Some("opus"),
                        (5, b"BSSD") => Some("s302m"),
                        (0x7F, [0x80, n, ..]) => {
                            channels = *n;
                            found
                        }
                        _ => found,
                    };
                    j += 2 + d[1] as usize;
                }
                let Some(n) = found else { continue };
                n
            }
            _ => continue,
        };
        return Some((name, (e[1] as u16 & 0x1F) << 8 | e[2] as u16, channels));
    }
    None
}

/// Whether a transport or program stream or an FLV says it has pictures (its program table, its
/// system header, its header), whether or not it has any.
pub fn declares_video(path: &Path) -> bool {
    let Ok(mut f) = File::open(path).map(|f| BufReader::with_capacity(1 << 16, f)) else { return false };
    let mut head = Vec::new();
    if (&mut f).take(1 << 14).read_to_end(&mut head).is_err() || f.seek(SeekFrom::Start(0)).is_err() {
        return false;
    }
    if head.starts_with(b"FLV\x01") {
        return head.get(4).is_some_and(|flags| flags & 1 != 0);
    }
    if head.starts_with(&[0, 0, 1, 0xBA]) {
        // The system header's streams: 0xE0 to 0xEF are video.
        let Some(at) = head.windows(4).position(|w| w == [0, 0, 1, 0xBB]) else { return false };
        let len = head.get(at + 4..at + 6).map_or(0, |b| (b[0] as usize) << 8 | b[1] as usize);
        return head.get(at + 12..(at + 6 + len).min(head.len())).is_some_and(|s| s.as_chunks::<3>().0.iter().any(|e| e[0] & 0xF0 == 0xE0));
    }
    let Some((size, sync)) = ts_layout(&head) else { return false };
    let Some(t) = ts_pmt(&mut f, size, sync) else { return false };
    let Some(mut i) = t.get(10..12).map(|b| 12 + ((b[0] as usize & 15) << 8 | b[1] as usize)) else { return false };
    while let Some(e) = t.get(i..i + 5) {
        // MPEG-1/2, MPEG-4, H.264, HEVC, VVC, VC-1, AVS.
        if matches!(e[0], 1 | 2 | 0x10 | 0x1B | 0x24 | 0x33 | 0x42 | 0xD1 | 0xEA) {
            return true;
        }
        i += 5 + ((e[3] as usize & 15) << 8 | e[4] as usize);
    }
    false
}

/// The first program's map table of a transport stream (without its checksum), from its first
/// part.
fn ts_pmt(f: &mut impl Read, size: usize, sync: usize) -> Option<Vec<u8>> {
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
            pid = t.get(8..)?.as_chunks::<4>().0.iter().find(|c| c[..2] != [0, 0]).map(|c| (c[2] as u16 & 0x1F) << 8 | c[3] as u16)?;
            table.clear();
            continue;
        }
        return Some(t.to_vec());
    }
    None
}

/// Fills `b`; false when the file ends first.
pub(super) fn read(f: &mut impl Read, b: &mut [u8]) -> Result<bool> {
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

/// The first sound stream of a transport stream, when it is AAC (ADTS), AC-3, MPEG audio or Opus.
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
            (0xBD | 0xFD | 0xC0..=0xDF, [0x0B, 0x77, ..]) => (Framing::Ac3, Format::Ac3),
            (0xC0..=0xDF, b) if adts(b).is_some() => (Framing::Adts, Format::Aac(Vec::new())),
            // Packets may start in the middle of a frame, whose sound may look like another's
            // start: the tables say what it is, and one that the next follows on which layer.
            (0xC0..=0xDF, b) => {
                let pid = (p[1] as u16 & 0x1F) << 8 | p[2] as u16;
                let seems = layer(b);
                f.seek(SeekFrom::Start(0))?;
                match (ts_sound(f, size, sync).filter(|s| s.1 == pid).map(|s| s.0), seems) {
                    (Some("aac"), _) => (Framing::Adts, Format::Aac(Vec::new())),
                    (Some("mp2"), _) | (None, Some(_)) => {
                        let sound = pid_data(f, size, sync, pid)?;
                        let Some(l) = mpeg_row(&sound, 2).map(|r| r.0).or(seems) else { return Ok(None) };
                        (Framing::Mpeg, Format::Mpeg(l))
                    }
                    // Other sound comes first: the system's.
                    _ => return Ok(None),
                }
            }
            // The same.
            (0xBD | 0xFD, [0x7F, 0xFE, ..]) => return Ok(None),
            (0xBD, b) if opus_unit(b).is_some() => {
                f.seek(SeekFrom::Start(0))?;
                let Some(head) = ts_sound(f, size, sync).filter(|s| s.0 == "opus").and_then(|s| opus_head(s.2)) else { return Ok(None) };
                (Framing::Opus, Format::Opus(head))
            }
            _ => continue,
        };
        return Ok(Some(((p[1] as u16 & 0x1F) << 8 | p[2] as u16, framing, format)));
    }
    Ok(None)
}

/// What a transport stream's packets numbered `pid` hold at the beginning, without their headers.
fn pid_data(f: &mut BufReader<File>, size: usize, sync: usize, pid: u16) -> Result<Vec<u8>> {
    f.seek(SeekFrom::Start(0))?;
    let (mut p, mut at) = ([0u8; 192], 0);
    let (mut out, mut begun) = (Vec::new(), false);
    while at < PROBE && out.len() < 1 << 15 && read(f, &mut p[..size])? {
        at += size as u64;
        let p = &p[sync..sync + 188];
        if p[0] != 0x47 || (p[1] as u16 & 0x1F) << 8 | p[2] as u16 != pid || p[3] & 0x10 == 0 {
            continue;
        }
        let Some(mut d) = p.get(if p[3] & 0x20 != 0 { 5 + p[4] as usize } else { 4 }..) else { continue };
        if p[1] & 0x40 != 0 {
            begun = true;
            d = pes_header(d).and_then(|h| d.get(h.0..)).unwrap_or_default();
        }
        if begun {
            out.extend_from_slice(d);
        }
    }
    Ok(out)
}

/// The next PES packet of a program stream, header included.
pub(super) fn next_pes(f: &mut BufReader<File>) -> Result<Option<Vec<u8>>> {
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
            let mut p = vec![0, 0, 1, b[0], len[0], len[1]];
            // (The last one may be cut off.)
            let n = f.take(u16::from_be_bytes(len) as u64).read_to_end(&mut p)?;
            return Ok((n > 0).then_some(p));
        }
    }
}

/// The first sound stream of a program stream, when it is AC-3 or MPEG audio: its number and,
/// for AC-3 on DVDs, the number in front of its data.
#[allow(clippy::type_complexity)]
fn find_ps(f: &mut BufReader<File>) -> Result<Option<(u8, Option<u8>, Format)>> {
    f.seek(SeekFrom::Start(0))?;
    // The MPEG audio found first, and what looks like its layer.
    let (mut mpeg, mut seems) = (None, None);
    let mut sound = Vec::new();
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
            // Packets may start in the middle of a frame, whose sound may look like another's
            // start: one that the next follows on is meant.
            id @ 0xC0..=0xDF if *mpeg.get_or_insert(id) == id => {
                let data = pes_header(&p).and_then(|h| p.get(h.0..)).unwrap_or_default();
                seems = seems.or_else(|| data.windows(2).find_map(layer));
                sound.extend_from_slice(data);
                if let Some((l, _)) = mpeg_row(&sound, 2) {
                    return Ok(Some((id, None, Format::Mpeg(l))));
                }
                if sound.len() > MOST {
                    break;
                }
            }
            _ => {}
        }
    }
    Ok(mpeg.zip(seems).map(|(id, l)| (id, None, Format::Mpeg(l))))
}

/// The layer of the first MPEG audio frame in `b` that others like it follow, `n` in all, and
/// where it is.
fn mpeg_row(b: &[u8], n: usize) -> Option<(u8, usize)> {
    (0..b.len()).find_map(|start| {
        let first = mpeg(&b[start..])?;
        let mut at = start + first.0;
        for _ in 1..n {
            let next = b.get(at..).and_then(mpeg).filter(|f| (f.2, f.3) == (first.2, first.3))?;
            at += next.0;
        }
        Some((first.3, start))
    })
}

/// The first sound stream of an AVI when it is AC-3, MP3, MP2, Vorbis or FLAC, as its chunks are named, and its length.
#[allow(clippy::type_complexity)]
fn find_avi(f: &mut BufReader<File>) -> Result<Option<([u8; 2], Option<f64>, u16, Option<AviSound>)>> {
    Ok(avi_sound(f)?.filter(|s| (matches!(s.0, 0x2000 | EAC3 | 0x50 | 0x55 | VORBIS | FLAC | AAC) || own_pcm(s.0).is_some()) && s.1 < 100).map(|(tag, n, secs, extra)| ([b'0' + n / 10, b'0' + n % 10], (secs > 0.0).then_some(secs), tag, extra)))
}

/// Vorbis in an AVI, as FFmpeg writes and reads it.
const VORBIS: u16 = 0x566F;
/// And FLAC.
const FLAC: u16 = 0xF1AC;
/// AAC, a frame a chunk, its AudioSpecificConfig in the stream's format.
const AAC: u16 = 0xFF;
const EAC3: u16 = 0x87AF;
/// Not a number any file has: samples of 64-bit floating point.
const DOUBLE: u16 = 0xFF85;

/// The kinds of PCM read here, their name and bytes a sample, as numbered by [`pcm_tag`].
const OWN_PCM: [(&str, u32); 8] = [("pcm_u8", 1), ("pcm_s16le", 2), ("pcm_s24le", 3), ("pcm_s32le", 4), ("pcm_f32le", 4), ("pcm_f64le", 8), ("pcm_alaw", 1), ("pcm_mulaw", 1)];

/// A WAVEFORMATEX's PCM (WAVE_FORMAT_PCM, _IEEE_FLOAT, _ALAW, _MULAW) of `bits` a sample, as a
/// number of our own past the real ones.
fn pcm_tag(tag: u16, bits: u16) -> Option<u16> {
    let i = match (tag, bits) {
        (1, 8) => 0,
        (1, 16) => 1,
        (1, 24) => 2,
        (1, 32) => 3,
        (3, 32) => 4,
        (3, 64) => 5,
        (6, 8) => 6,
        (7, 8) => 7,
        _ => return None,
    };
    Some(0xFF80 + i)
}

/// What [`pcm_tag`] gave: the name and bytes a sample.
fn own_pcm(tag: u16) -> Option<(&'static str, u32)> {
    OWN_PCM.get(tag.checked_sub(0xFF80)? as usize).copied()
}

/// Of an AVI's sound: its sample rate, what the decoder needs to know, and how long a chunk of it
/// is for the file's clock, in seconds (0: by its bytes).
/// And how many bytes count as one chunk (0: any number).
type AviSound = (u32, Vec<u8>, f64, u16);

/// What an Ogg file's sound is, by its headers.
fn ogg_format(headers: &[u8]) -> Format {
    if headers.starts_with(b"OpusHead") { Format::Opus(headers.to_vec()) } else { Format::Vorbis(headers.to_vec()) }
}

/// The first sound stream of an AVI: its format's number, its own and its length, and its sample
/// rate and what the decoder needs to know.
#[allow(clippy::type_complexity)]
fn avi_sound(f: &mut BufReader<File>) -> Result<Option<(u16, u8, f64, Option<AviSound>)>> {
    f.seek(SeekFrom::Start(12))?;
    let mut head = Vec::new();
    f.take(1 << 20).read_to_end(&mut head)?;
    let le = |b: &[u8], at: usize| b.get(at..at + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]));
    let (mut i, mut n, mut sound, mut tick) = (0usize, 0u8, None, 0.0);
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
                tick = if rate > 0 && le(data, 44) == Some(0) { scale as f64 / rate as f64 } else { 0.0 };
                sound = data.starts_with(b"auds").then_some(if rate > 0 { count as f64 * scale as f64 / rate as f64 } else { 0.0 });
            }
            b"strf" => {
                if let Some(secs) = sound {
                    let tag = |at: usize| data.get(at..at + 2).map(|t| u16::from_le_bytes([t[0], t[1]]));
                    // (FFmpeg takes no such small number for MP2.)
                    let align = tag(12).filter(|a| *a > 4 || tag(0) != Some(0x50)).unwrap_or(0);
                    let (count, bits) = (tag(2), tag(14));
                    // WAVE_FORMAT_EXTENSIBLE: the real one starts its last field.
                    let tag = tag(0).map(|t| if t == 0xFFFE { tag(24).unwrap_or(t) } else { t });
                    // PCM is read here: Windows' reader of AVIs leaves out its first 2 ms.
                    if let (Some(t), Some(channels @ 1..=64), Some(rate @ 1..)) = (tag.zip(bits).and_then(|(t, b)| pcm_tag(t, b)), count, le(data, 4)) {
                        return Ok(Some((t, n.saturating_sub(1), secs, Some((rate, vec![channels as u8], tick, align)))));
                    }
                    let extra = le(data, 4).filter(|r| *r > 0).zip(data.get(18..size as usize)).map(|(rate, b)| (rate, b.to_vec(), tick, align));
                    return Ok(tag.map(|t| (t, n.saturating_sub(1), secs, extra)));
                }
            }
            _ => {}
        }
        i = i.checked_add(8 + size as usize + (size & 1) as usize).ok_or_else(|| anyhow!("a broken AVI"))?;
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    /// H.264 written as in MP4 inside an MPEG stream: lengths of 0x140 and 0x144 bytes look like
    /// HEVC's VPS and PPS codes. Without the VPS's fixed bits it isn't HEVC.
    #[test]
    fn lengths_like_hevc_codes_are_not_hevc() {
        let mut b = vec![0, 0, 1, 0x40, 1, 0x0C, 1, 0x12, 0x34];
        b.extend([0x55; 40]);
        b.extend([0, 0, 1, 0x42, 1, 1, 1, 0x60]);
        b.extend([0x55; 40]);
        b.extend([0, 0, 1, 0x44, 1, 0xC1]);
        assert_eq!(super::video(&b), None);
        // A real VPS has them.
        b[7..9].copy_from_slice(&[0xFF, 0xFF]);
        assert_eq!(super::video(&b), Some("hevc"));
    }
}
