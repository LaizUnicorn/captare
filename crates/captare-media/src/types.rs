//! What the parts of the engine hand each other: tracks, compressed packets, raw pictures
//! and sound.
//!
//! Conventions, the same in every container and codec module:
//! * Times are integers in the track's [`Track::time_base`].
//! * H.264 and HEVC packets are length-prefixed (4-byte big-endian NAL sizes, as in MP4 and
//!   Matroska); their [`Track::extradata`] is the avcC / hvcC record. [`annexb_to_lengths`]
//!   converts an encoder's Annex B output.
//! * AAC packets are raw (no ADTS header); extradata is the AudioSpecificConfig.
//! * Opus extradata is the OpusHead (RFC 7845); VP9 and AV1 extradata may be empty (AV1: the
//!   av1C record when known).

use std::fmt;

/// A fraction: a time base (seconds per tick) or a frame rate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Rational {
    pub num: i64,
    pub den: i64,
}

impl Rational {
    pub const fn new(num: i64, den: i64) -> Rational {
        Rational { num, den }
    }

    pub fn as_f64(self) -> f64 {
        self.num as f64 / self.den as f64
    }

    /// The reciprocal.
    pub fn inv(self) -> Rational {
        Rational { num: self.den, den: self.num }
    }
}

impl fmt::Display for Rational {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.num, self.den)
    }
}

/// `a * b / c` rounded to nearest (ties away from zero), without overflow: FFmpeg's
/// `av_rescale_rnd(a, b, c, AV_ROUND_NEAR_INF)`.
pub fn rescale(a: i64, b: i64, c: i64) -> i64 {
    rescale_rnd(a, b, c, Round::NearInf)
}

/// Rounding of [`rescale_rnd`], as FFmpeg's `AVRounding`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Round {
    Zero,
    Inf,
    Down,
    Up,
    NearInf,
}

/// `a * b / c` with the given rounding (FFmpeg's `av_rescale_rnd`).
pub fn rescale_rnd(a: i64, b: i64, c: i64, rnd: Round) -> i64 {
    assert!(c > 0, "rescale by {c}");
    let (a, b, c) = (a as i128, b as i128, c as i128);
    let p = a * b;
    let neg = p < 0;
    let ap = p.abs();
    let r = match rnd {
        Round::Zero => ap / c,
        Round::Inf => (ap + c - 1) / c,
        Round::NearInf => (ap + c / 2) / c,
        Round::Down => {
            if neg {
                (ap + c - 1) / c
            } else {
                ap / c
            }
        }
        Round::Up => {
            if neg {
                ap / c
            } else {
                (ap + c - 1) / c
            }
        }
    };
    let r = if neg { -r } else { r };
    r.clamp(i64::MIN as i128, i64::MAX as i128) as i64
}

/// The largest time taken from a file. Only damaged files have larger ones, and a few of these
/// can be added without an overflow.
pub const MAX_TIME: i64 = 1 << 58;

/// `t` from time base `from` to time base `to` (FFmpeg's `av_rescale_q`), at most [`MAX_TIME`].
pub fn rescale_q(t: i64, from: Rational, to: Rational) -> i64 {
    rescale(t, from.num * to.den, from.den * to.num).clamp(-MAX_TIME, MAX_TIME)
}

/// A compressed format.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Codec {
    H264,
    Hevc,
    Vp8,
    Vp9,
    Av1,
    Aac,
    Opus,
    Mp3,
    Vorbis,
    Flac,
    /// Signed 16-bit little-endian PCM.
    PcmS16le,
    /// 32-bit float little-endian PCM.
    PcmF32le,
    /// Anything else a demuxer found, by its container's name for it.
    Other,
}

impl Codec {
    pub fn is_video(self) -> bool {
        matches!(self, Codec::H264 | Codec::Hevc | Codec::Vp8 | Codec::Vp9 | Codec::Av1)
    }

    /// The name ffmpeg prints for it (what Captare's probe reported).
    pub fn name(self) -> &'static str {
        match self {
            Codec::H264 => "h264",
            Codec::Hevc => "hevc",
            Codec::Vp8 => "vp8",
            Codec::Vp9 => "vp9",
            Codec::Av1 => "av1",
            Codec::Aac => "aac",
            Codec::Opus => "opus",
            Codec::Mp3 => "mp3",
            Codec::Vorbis => "vorbis",
            Codec::Flac => "flac",
            Codec::PcmS16le => "pcm_s16le",
            Codec::PcmF32le => "pcm_f32le",
            Codec::Other => "unknown",
        }
    }
}

/// What a track carries.
#[derive(Debug, Clone, PartialEq)]
pub enum TrackKind {
    Video {
        width: u32,
        height: u32,
        /// The nominal frame rate, when known.
        frame_rate: Option<Rational>,
    },
    Audio {
        sample_rate: u32,
        channels: u16,
    },
    /// Subtitles, data: carried over by remuxing where the container allows, else dropped.
    Other,
}

/// One track of a file.
#[derive(Debug, Clone, PartialEq)]
pub struct Track {
    pub codec: Codec,
    pub kind: TrackKind,
    pub time_base: Rational,
    /// avcC, hvcC, AudioSpecificConfig, OpusHead... (see the module notes).
    pub extradata: Vec<u8>,
    /// The track's duration in its time base, when the container says.
    pub duration: Option<i64>,
    /// The container's own name for the codec (fourcc / Matroska codec id), for messages.
    pub codec_tag: String,
}

impl Track {
    pub fn is_video(&self) -> bool {
        matches!(self.kind, TrackKind::Video { .. })
    }

    pub fn is_audio(&self) -> bool {
        matches!(self.kind, TrackKind::Audio { .. })
    }
}

/// One compressed frame (or audio block) of a track.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Packet {
    pub track: usize,
    pub pts: i64,
    pub dts: i64,
    /// 0 when unknown.
    pub duration: i64,
    pub keyframe: bool,
    pub data: Vec<u8>,
}

/// Raw picture layouts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PixelFormat {
    /// 8-bit B, G, R, A per pixel (what Windows screen capture and gpui use).
    Bgra,
    /// Planar Y, U, V; U and V at half width and height.
    Yuv420p,
    /// Y plane, then interleaved U/V at half width and height.
    Nv12,
    /// Planar Y, U, V at full size.
    Yuv444p,
    /// The other planar Y, U, V layouts decoders give: U and V halved `h` times across and `v`
    /// times down, `depth` bits a sample (two bytes each, little endian, above 8).
    Yuv { h: u8, v: u8, depth: u8 },
    /// Y only, `depth` bits a sample as above.
    Gray { depth: u8 },
}

impl PixelFormat {
    /// The planar YUV format of this subsampling and depth.
    pub fn yuv(h: u8, v: u8, depth: u8) -> PixelFormat {
        match (h, v, depth) {
            (1, 1, 8) => PixelFormat::Yuv420p,
            (0, 0, 8) => PixelFormat::Yuv444p,
            _ => PixelFormat::Yuv { h, v, depth },
        }
    }

    /// Bits a sample.
    pub fn depth(self) -> u8 {
        match self {
            PixelFormat::Yuv { depth, .. } | PixelFormat::Gray { depth } => depth,
            _ => 8,
        }
    }

    /// How many times U and V are halved across and down.
    pub fn chroma(self) -> (u32, u32) {
        match self {
            PixelFormat::Yuv420p | PixelFormat::Nv12 => (1, 1),
            PixelFormat::Yuv { h, v, .. } => (h as u32, v as u32),
            PixelFormat::Bgra | PixelFormat::Yuv444p | PixelFormat::Gray { .. } => (0, 0),
        }
    }

    pub fn planes(self) -> usize {
        match self {
            PixelFormat::Bgra | PixelFormat::Gray { .. } => 1,
            PixelFormat::Nv12 => 2,
            _ => 3,
        }
    }

    /// Bytes a row and rows of plane `p` of a `w` x `h` picture.
    pub fn plane_bytes(self, w: u32, h: u32, p: usize) -> (usize, usize) {
        let (sx, sy) = if p == 0 { (0, 0) } else { self.chroma() };
        let (w, h) = ((w as usize).div_ceil(1 << sx), (h as usize).div_ceil(1 << sy));
        match self {
            PixelFormat::Bgra => (w * 4, h),
            PixelFormat::Nv12 if p > 0 => (w * 2, h),
            _ => (w * if self.depth() > 8 { 2 } else { 1 }, h),
        }
    }
}

/// A raw picture. `planes[i]` has `strides[i]` bytes per row.
#[derive(Debug, Clone, PartialEq)]
pub struct VideoFrame {
    pub format: PixelFormat,
    pub width: u32,
    pub height: u32,
    pub planes: Vec<Vec<u8>>,
    pub strides: Vec<usize>,
    /// In the time base of the stream it belongs to.
    pub pts: i64,
}

impl VideoFrame {
    /// A BGRA picture from tightly packed rows.
    pub fn bgra(width: u32, height: u32, pixels: Vec<u8>, pts: i64) -> VideoFrame {
        debug_assert_eq!(pixels.len(), width as usize * height as usize * 4);
        VideoFrame { format: PixelFormat::Bgra, width, height, planes: vec![pixels], strides: vec![width as usize * 4], pts }
    }
}

/// Raw sound: interleaved 32-bit float samples.
#[derive(Debug, Clone, PartialEq)]
pub struct AudioFrame {
    pub sample_rate: u32,
    pub channels: u16,
    pub samples: Vec<f32>,
    /// In samples (1 / sample_rate), from the start of the stream.
    pub pts: i64,
}

impl AudioFrame {
    /// Samples per channel.
    pub fn len(&self) -> usize {
        self.samples.len() / self.channels.max(1) as usize
    }

    pub fn is_empty(&self) -> bool {
        self.samples.is_empty()
    }
}

/// Annex B (start codes) to length-prefixed NAL units, dropping empty ones.
pub fn annexb_to_lengths(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len() + 16);
    for nal in annexb_nals(data) {
        out.extend_from_slice(&(nal.len() as u32).to_be_bytes());
        out.extend_from_slice(nal);
    }
    out
}

/// The NAL units of an Annex B stream (start codes removed, trailing zeros trimmed).
pub fn annexb_nals(data: &[u8]) -> Vec<&[u8]> {
    let mut starts = Vec::new();
    let mut i = 0;
    while i + 3 <= data.len() {
        if data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1 {
            starts.push((i, i + 3));
            i += 3;
        } else {
            i += 1;
        }
    }
    let mut nals = Vec::with_capacity(starts.len());
    for (k, &(_, begin)) in starts.iter().enumerate() {
        let mut end = starts.get(k + 1).map(|&(s, _)| s).unwrap_or(data.len());
        while end > begin && data[end - 1] == 0 {
            end -= 1;
        }
        if end > begin {
            nals.push(&data[begin..end]);
        }
    }
    nals
}

/// The NAL units of a length-prefixed packet (`len_size` bytes per length, usually 4).
pub fn length_nals(data: &[u8], len_size: usize) -> Vec<&[u8]> {
    let mut nals = Vec::new();
    let mut i = 0;
    while i + len_size <= data.len() {
        let mut n = 0usize;
        for b in &data[i..i + len_size] {
            n = (n << 8) | *b as usize;
        }
        i += len_size;
        if n == 0 || i + n > data.len() {
            break;
        }
        nals.push(&data[i..i + n]);
        i += n;
    }
    nals
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rescaling_rounds_like_ffmpeg() {
        assert_eq!(rescale(1, 1, 3), 0);
        assert_eq!(rescale(2, 1, 3), 1);
        assert_eq!(rescale(-2, 1, 3), -1);
        assert_eq!(rescale_q(30, Rational::new(1, 30), Rational::new(1, 90000)), 90000);
        assert_eq!(rescale_rnd(5, 1, 2, Round::Down), 2);
        assert_eq!(rescale_rnd(-5, 1, 2, Round::Down), -3);
        assert_eq!(rescale_rnd(i64::MAX, 2, 1, Round::NearInf), i64::MAX);
    }

    #[test]
    fn annexb_round_trip() {
        let annexb = [0, 0, 0, 1, 0x67, 1, 2, 0, 0, 1, 0x68, 3, 0, 0, 0, 1, 0x65, 9, 9, 0];
        let l = annexb_to_lengths(&annexb);
        assert_eq!(length_nals(&l, 4), vec![&[0x67, 1, 2][..], &[0x68, 3], &[0x65, 9, 9]]);
    }
}
