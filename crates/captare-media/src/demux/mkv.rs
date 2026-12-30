//! Matroska and WebM reader, from files and from live streams.
//!
//! Follows FFmpeg's libavformat/matroskadec.c: the header (EBML header, SeekHead, Info,
//! Tracks, Tags, Cues), the track set-up (`matroska_parse_tracks`, `mka_parse_audio`,
//! `mkv_parse_video`, colour, ContentEncoding header stripping), clusters and blocks
//! (`matroska_parse_cluster`, `matroska_parse_block`, `matroska_parse_laces`,
//! `matroska_parse_frame`), resyncing after damage (`matroska_resync`) and seeking
//! (`matroska_read_seek`), plus libavformat/matroska.c (codec ids). Rust port of FFmpeg
//! (LGPL-2.1-or-later), see NOTICE.
//!
//! Elements of unknown size (a live Segment and Clusters, as GStreamer's `matroskamux
//! streamable=true` writes them) end where an element that cannot be their child starts, as
//! in FFmpeg. [`MkvReader::from_stream`] reads a pipe incrementally: each
//! [`MkvReader::read_packet`] reads only as far as the next block.
//!
//! Matroska stores presentation times only: `Packet::dts` is the pts.

use std::collections::VecDeque;
use std::fs::File;
use std::io::{self, BufReader, Read, Seek, SeekFrom};
use std::path::Path;

use anyhow::{Context, Result, anyhow, bail};

use super::ebml::*;
use crate::mux::mkv::{
    BitReader, BlockExtra, FieldOrder, MkvOptions, MkvTrackOptions, MkvVideoProps, av1_color_from_av1c, opus_packet_duration,
};
use crate::types::{Codec, Packet, Rational, Track, TrackKind, rescale_q};

/// Largest binary element read (FFmpeg's limit for `EBML_BIN`).
const MAX_BIN: u64 = 0x1000_0000;
/// Largest master element read whole (header elements: Tracks, Tags, Cues...).
const MAX_MASTER: u64 = 0x1000_0000;
const NS: Rational = Rational::new(1, 1_000_000_000);

/// What a track says beyond [`Track`].
#[derive(Debug, Clone, PartialEq, Default)]
pub struct MkvTrackInfo {
    pub number: u64,
    pub uid: u64,
    /// 1 video, 2 audio, 0x11 subtitle, 0x21 metadata.
    pub track_type: u64,
    pub codec_id: String,
    pub name: Option<String>,
    /// As stored (`eng` when absent, FFmpeg's default).
    pub language: String,
    pub default: bool,
    pub forced: bool,
    pub codec_delay_ns: u64,
    pub seek_preroll_ns: u64,
    /// CodecDelay in samples (`AVCodecParameters.initial_padding`; 48 kHz for Opus).
    pub initial_padding: i64,
    pub default_duration_ns: u64,
    pub bit_depth: u64,
    pub video: MkvVideoProps,
    /// The track's tags (`DURATION`, `ENCODER`...).
    pub tags: Vec<(String, String)>,
}

#[derive(Debug, Clone, Default)]
struct Encoding {
    scope: u64,
    ty: u64,
    algo: u64,
    settings: Vec<u8>,
}

#[derive(Debug, Clone, Copy)]
struct Colour {
    matrix: u64,
    range: u64,
    transfer: u64,
    primaries: u64,
    siting_h: u64,
    siting_v: u64,
    max_cll: u64,
    max_fall: u64,
}

impl Default for Colour {
    fn default() -> Colour {
        Colour { matrix: 2, range: 0, transfer: 2, primaries: 2, siting_h: 0, siting_v: 0, max_cll: 0, max_fall: 0 }
    }
}

#[derive(Debug, Clone)]
struct TrackDesc {
    info: MkvTrackInfo,
    codec_priv: Vec<u8>,
    time_scale: f64,
    pixel_width: u64,
    pixel_height: u64,
    display_width: i64,
    display_height: i64,
    display_unit: u64,
    /// Left, right, top, bottom.
    crop: [u64; 4],
    frame_rate: f64,
    interlaced: u64,
    field_order: u64,
    colour: Option<Colour>,
    sample_rate: f64,
    out_sample_rate: f64,
    channels: u64,
    encodings: Vec<Encoding>,
    /// Projection: (ProjectionType, has ProjectionPrivate, PoseYaw, PosePitch, PoseRoll).
    projection: (u64, bool, f64, f64, f64),
}

const ID_VIDEOPROJECTION: u32 = 0x7670;
const ID_VIDEOPROJECTIONTYPE: u32 = 0x7671;
const ID_VIDEOPROJECTIONPRIVATE: u32 = 0x7672;
const ID_VIDEOPROJECTIONPOSEYAW: u32 = 0x7673;
const ID_VIDEOPROJECTIONPOSEPITCH: u32 = 0x7674;
const ID_VIDEOPROJECTIONPOSEROLL: u32 = 0x7675;

/// `mkv_create_display_matrix` (matroskadec.c) with libavutil/display.c's
/// `av_display_rotation_set` and `av_display_matrix_flip`: the display matrix of a
/// rectangular projection's pose, None when there is none.
fn projection_matrix(p: (u64, bool, f64, f64, f64)) -> Option<[i32; 9]> {
    let (ty, _, yaw, pitch, roll) = p;
    if ty != 0 || (pitch == 0.0 && yaw == 0.0 && roll == 0.0) {
        return None;
    }
    if pitch != 0.0 || (yaw != 0.0 && yaw != 180.0 && yaw != -180.0) || roll.is_nan() {
        log::warn!("Matroska: ignoring non-2D rectangular projection (yaw {yaw}, pitch {pitch}, roll {roll})");
        return None;
    }
    let hflip = yaw != 0.0;
    let angle = roll * (2.0 * hflip as i32 as f64 - 1.0);
    let radians = -angle * std::f64::consts::PI / 180.0;
    let (c, sn) = (radians.cos(), radians.sin());
    let conv = |x: f64| (x * 65536.0) as i32;
    let mut m = [0i32; 9];
    m[0] = conv(c);
    m[1] = conv(-sn);
    m[3] = conv(sn);
    m[4] = conv(c);
    m[8] = 1 << 30;
    if hflip {
        for (i, v) in m.iter_mut().enumerate() {
            if i % 3 == 0 {
                *v = v.wrapping_neg();
            }
        }
    }
    Some(m)
}

/// A demuxed track and how to read its blocks.
struct TrackRt {
    number: u64,
    time_scale: f64,
    codec_delay_tb: i64,
    default_duration: u64,
    /// Header stripping prefix (FFmpeg's `needs_decoding` with algorithm 3).
    strip_header: Option<Vec<u8>>,
    /// Packets are dropped (compressed with an algorithm not ported).
    drop: bool,
    is_subtitle: bool,
    end_timecode: i64,
}

#[derive(Debug)]
enum Fail {
    /// Clean end of the input at an element boundary.
    Eof,
    /// The input ended inside an element.
    Truncated(u64),
    /// Damaged data at this position.
    Invalid(u64, String),
    Io(io::Error),
}

type PResult<T> = std::result::Result<T, Fail>;

impl From<io::Error> for Fail {
    fn from(e: io::Error) -> Fail {
        Fail::Io(e)
    }
}

fn fail_to_anyhow(f: Fail) -> anyhow::Error {
    match f {
        Fail::Eof => anyhow!("Matroska: unexpected end of file"),
        Fail::Truncated(p) => anyhow!("Matroska: file ended prematurely at byte {p}"),
        Fail::Invalid(p, m) => anyhow!("Matroska: invalid data at byte {p}: {m}"),
        Fail::Io(e) => anyhow::Error::new(e).context("Matroska: read error"),
    }
}

/// Buffered input that knows its absolute position and seeks when the source can.
struct Src<R: Read> {
    r: R,
    buf: Vec<u8>,
    start: usize,
    /// Absolute position of `buf[start]`.
    pos: u64,
    eof: bool,
    seek: Option<fn(&mut R, u64) -> io::Result<u64>>,
    len: Option<u64>,
}

fn seek_fn<R: Seek>(r: &mut R, pos: u64) -> io::Result<u64> {
    r.seek(SeekFrom::Start(pos))
}

impl<R: Read> Src<R> {
    fn avail(&self) -> usize {
        self.buf.len() - self.start
    }

    /// Makes `n` bytes available if the input has them; false at its end. Reads in chunks,
    /// so a huge claimed size costs memory only as data really arrives.
    fn fill(&mut self, n: usize) -> io::Result<bool> {
        while self.avail() < n {
            if self.eof {
                return Ok(false);
            }
            if self.start > 0 && (self.start >= 1 << 16 || self.start * 2 >= self.buf.len()) {
                self.buf.drain(..self.start);
                self.start = 0;
            }
            let want = (n - self.avail()).clamp(1 << 15, 1 << 22);
            let old = self.buf.len();
            self.buf.resize(old + want, 0);
            let got = loop {
                match self.r.read(&mut self.buf[old..]) {
                    Ok(g) => break g,
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                    Err(e) => {
                        self.buf.truncate(old);
                        return Err(e);
                    }
                }
            };
            self.buf.truncate(old + got);
            if got == 0 {
                self.eof = true;
            }
        }
        Ok(true)
    }

    fn peek(&mut self, n: usize) -> io::Result<&[u8]> {
        self.fill(n)?;
        let end = self.start + n.min(self.avail());
        Ok(&self.buf[self.start..end])
    }

    fn consume(&mut self, n: usize) {
        self.start += n;
        self.pos += n as u64;
    }

    /// Reads exactly `n` bytes.
    fn take(&mut self, n: u64) -> PResult<Vec<u8>> {
        if let Some(len) = self.len
            && self.pos.saturating_add(n) > len
        {
            return Err(Fail::Truncated(len));
        }
        let n = usize::try_from(n).map_err(|_| Fail::Invalid(self.pos, "element too large".into()))?;
        if !self.fill(n)? {
            return Err(Fail::Truncated(self.pos + self.avail() as u64));
        }
        let v = self.buf[self.start..self.start + n].to_vec();
        self.consume(n);
        Ok(v)
    }

    fn skip(&mut self, n: u64) -> PResult<()> {
        if n <= self.avail() as u64 {
            self.consume(n as usize);
            return Ok(());
        }
        if self.seek.is_some() {
            let target = self.pos.saturating_add(n);
            if let Some(len) = self.len
                && target > len
            {
                return Err(Fail::Truncated(len));
            }
            self.seek_to(target)?;
            return Ok(());
        }
        let mut left = n;
        while left > 0 {
            let chunk = left.min(1 << 20) as usize;
            if !self.fill(chunk)? {
                return Err(Fail::Truncated(self.pos + self.avail() as u64));
            }
            self.consume(chunk);
            left -= chunk as u64;
        }
        Ok(())
    }

    fn seek_to(&mut self, pos: u64) -> io::Result<()> {
        let buf_start = self.pos - self.start as u64;
        if pos >= buf_start && pos <= buf_start + self.buf.len() as u64 {
            self.start = (pos - buf_start) as usize;
            self.pos = pos;
            return Ok(());
        }
        let Some(f) = self.seek else {
            return Err(io::Error::new(io::ErrorKind::Unsupported, "input is not seekable"));
        };
        f(&mut self.r, pos)?;
        self.buf.clear();
        self.start = 0;
        self.pos = pos;
        self.eof = false;
        Ok(())
    }

    /// An element header: `(id, size, header length)`. `Eof` only at a clean end.
    fn element_header(&mut self) -> PResult<(u32, u64, usize)> {
        let at = self.pos;
        let b = self.peek(12)?;
        if b.is_empty() {
            return Err(Fail::Eof);
        }
        let blen = b.len() as u64;
        let id_len = b[0].leading_zeros() as usize + 1;
        if b[0] == 0 || id_len > 4 {
            return Err(Fail::Invalid(at, format!("invalid element ID byte 0x{:02x}", b[0])));
        }
        let Some((id, il)) = read_id(b) else {
            return Err(Fail::Truncated(at + blen));
        };
        let rest = &b[il..];
        let Some(&first) = rest.first() else {
            return Err(Fail::Truncated(at + blen));
        };
        if first == 0 {
            return Err(Fail::Invalid(at, "invalid element size".into()));
        }
        let Some((size, sl)) = read_length(rest) else {
            return Err(Fail::Truncated(at + blen));
        };
        self.consume(il + sl);
        Ok((id, size, il + sl))
    }
}

struct ClusterState {
    end: Option<u64>,
    timecode: u64,
    pos: u64,
}

/// Matroska / WebM demuxer.
pub struct MkvReader<R: Read> {
    src: Src<R>,
    doc_type: String,
    time_scale: u64,
    duration: Option<f64>,
    /// The Segment Duration as FFmpeg's format duration, in microseconds.
    duration_us: Option<i64>,
    muxing_app: String,
    writing_app: String,
    title: Option<String>,
    tags: Vec<(String, String)>,
    tracks: Vec<Track>,
    infos: Vec<MkvTrackInfo>,
    /// Display matrices from the video tracks' Projection pose.
    matrices: Vec<Option<[i32; 9]>>,
    rt: Vec<TrackRt>,
    segment_start: u64,
    segment_end: Option<u64>,
    first_cluster: Option<u64>,
    cues_pos: Option<u64>,
    cues_parsed: bool,
    /// Keyframe positions per track: `(pts, cluster position)`, sorted.
    index: Vec<Vec<(i64, u64)>>,
    cluster: Option<ClusterState>,
    queue: VecDeque<(Packet, BlockExtra)>,
    done: bool,
    skip_to_keyframe: bool,
    /// Pictures are not wanted (FFmpeg's `-vn`): see `parse_block`.
    no_pictures: bool,
    skip_to_timecode: i64,
    /// Start of the last level 1 element, where a resync starts from.
    resync_pos: u64,
}

impl MkvReader<BufReader<File>> {
    /// Opens a file.
    pub fn open(path: &Path) -> Result<MkvReader<BufReader<File>>> {
        let f = File::open(path).with_context(|| format!("opening {}", path.display()))?;
        MkvReader::new(BufReader::new(f))
    }
}

impl<R: Read + Seek> MkvReader<R> {
    /// Reads the header of a seekable input (a file): SeekHead, Cues and Tags are used.
    pub fn new(mut r: R) -> Result<MkvReader<R>> {
        let start = r.stream_position()?;
        let len = r.seek(SeekFrom::End(0))?;
        r.seek(SeekFrom::Start(start))?;
        let src = Src { r, buf: Vec::new(), start: 0, pos: start, eof: false, seek: Some(seek_fn::<R>), len: Some(len) };
        MkvReader::init(src)
    }
}

impl<R: Read> MkvReader<R> {
    /// Reads the header of a stream that cannot seek (a pipe): blocks are read as they come.
    pub fn from_stream(r: R) -> Result<MkvReader<R>> {
        let src = Src { r, buf: Vec::new(), start: 0, pos: 0, eof: false, seek: None, len: None };
        MkvReader::init(src)
    }

    fn init(src: Src<R>) -> Result<MkvReader<R>> {
        let mut m = MkvReader {
            src,
            doc_type: String::new(),
            time_scale: 1_000_000,
            duration: None,
            duration_us: None,
            muxing_app: String::new(),
            writing_app: String::new(),
            title: None,
            tags: Vec::new(),
            tracks: Vec::new(),
            infos: Vec::new(),
            matrices: Vec::new(),
            rt: Vec::new(),
            segment_start: 0,
            segment_end: None,
            first_cluster: None,
            cues_pos: None,
            cues_parsed: false,
            index: Vec::new(),
            cluster: None,
            queue: VecDeque::new(),
            done: false,
            skip_to_keyframe: false,
            no_pictures: false,
            skip_to_timecode: 0,
            resync_pos: 0,
        };
        m.read_header().map_err(fail_to_anyhow)?;
        Ok(m)
    }

    /// The tracks, in file order; `Packet::track` indexes this.
    pub fn tracks(&self) -> &[Track] {
        &self.tracks
    }

    pub fn track_info(&self) -> &[MkvTrackInfo] {
        &self.infos
    }

    /// The display matrix FFmpeg derives from a video track's ProjectionPose (what matroskaenc
    /// writes for a rotated video), None when the track has none.
    pub fn display_matrix(&self, track: usize) -> Option<[i32; 9]> {
        self.matrices.get(track).copied().flatten()
    }

    /// `matroska` or `webm`.
    pub fn doc_type(&self) -> &str {
        &self.doc_type
    }

    pub fn is_webm(&self) -> bool {
        self.doc_type == "webm"
    }

    /// The Segment's Duration, in seconds.
    pub fn duration_secs(&self) -> Option<f64> {
        self.duration
    }

    /// The Segment's Duration in microseconds, exactly as FFmpeg's `AVFormatContext.duration`
    /// (truncated like matroskadec.c does).
    pub fn duration_us(&self) -> Option<i64> {
        self.duration_us
    }

    pub fn title(&self) -> Option<&str> {
        self.title.as_deref()
    }

    pub fn muxing_app(&self) -> &str {
        &self.muxing_app
    }

    pub fn writing_app(&self) -> &str {
        &self.writing_app
    }

    /// Global tags.
    pub fn tags(&self) -> &[(String, String)] {
        &self.tags
    }

    pub fn is_seekable(&self) -> bool {
        self.src.seek.is_some()
    }

    /// Writer options that carry this file over as ffmpeg's `-c copy` did (stream tags,
    /// language, flags, codec delay, colour...). `app` goes into the `ENCODER` tag, as the
    /// ffmpeg command line put its own name there.
    pub fn writer_options(&self, webm: bool, app: &str) -> MkvOptions {
        let mut metadata: Vec<(String, String)> =
            self.tags.iter().filter(|(k, _)| !k.eq_ignore_ascii_case("encoder")).cloned().collect();
        metadata.insert(0, ("encoder".into(), app.into()));
        let tracks = self
            .infos
            .iter()
            .map(|i| MkvTrackOptions {
                name: i.name.clone(),
                language: (i.language != "und").then(|| i.language.clone()),
                default: i.default,
                forced: i.forced,
                initial_padding: Some(i.initial_padding),
                frame_size: None,
                bit_depth: None,
                metadata: i.tags.clone(),
                video: i.video.clone(),
            })
            .collect();
        MkvOptions { webm, app: app.into(), title: self.title.clone(), metadata, tracks, ..MkvOptions::default() }
    }

    fn read_header(&mut self) -> PResult<()> {
        // EBML header.
        let (id, size, _) = self.src.element_header()?;
        if id != EBML_ID_HEADER {
            return Err(Fail::Invalid(0, "not an EBML file".into()));
        }
        if size == UNKNOWN_SIZE || size > 4096 {
            return Err(Fail::Invalid(0, "invalid EBML header".into()));
        }
        let h = self.src.take(size)?;
        let mut doc_type = "matroska".to_string();
        let (mut read_version, mut max_size, mut max_id, mut doc_read) = (1, 8, 4, 1);
        for (cid, v) in children(&h) {
            match cid {
                EBML_ID_DOCTYPE => doc_type = string_value(v),
                EBML_ID_EBMLREADVERSION => read_version = uint_value(v).unwrap_or(1),
                EBML_ID_EBMLMAXSIZELENGTH => max_size = uint_value(v).unwrap_or(8),
                EBML_ID_EBMLMAXIDLENGTH => max_id = uint_value(v).unwrap_or(4),
                EBML_ID_DOCTYPEREADVERSION => doc_read = uint_value(v).unwrap_or(1),
                _ => {}
            }
        }
        if read_version > 1 || max_size > 8 || max_id > 4 {
            return Err(Fail::Invalid(
                0,
                format!("EBML header using unsupported features (read version {read_version}, size length {max_size}, ID length {max_id})"),
            ));
        }
        if doc_type != "matroska" && doc_type != "webm" {
            return Err(Fail::Invalid(0, format!("unknown DocType {doc_type:?}")));
        }
        if doc_read > 3 {
            log::warn!("Matroska: DocTypeReadVersion {doc_read} is newer than supported, trying anyway");
        }
        self.doc_type = doc_type;

        // The Segment (skipping anything before it).
        loop {
            let at = self.src.pos;
            let (id, size, _) = self.src.element_header()?;
            if id == ID_SEGMENT {
                self.segment_start = self.src.pos;
                self.segment_end = (size != UNKNOWN_SIZE).then(|| self.src.pos.saturating_add(size));
                break;
            }
            if size == UNKNOWN_SIZE {
                return Err(Fail::Invalid(at, "unknown-size element before the Segment".into()));
            }
            self.src.skip(size)?;
        }

        let mut tracks_desc: Option<Vec<TrackDesc>> = None;
        let mut raw_tags: Vec<RawTag> = Vec::new();
        let mut seekhead: Vec<(u32, u64)> = Vec::new();
        let mut have_info = false;
        let mut have_tags = false;
        // Level 1 elements up to the first Cluster.
        loop {
            if let Some(end) = self.segment_end
                && self.src.pos >= end
            {
                break;
            }
            let at = self.src.pos;
            let (id, size, _) = match self.src.element_header() {
                Ok(x) => x,
                Err(Fail::Eof) => break,
                Err(e) => return Err(e),
            };
            if id == ID_CLUSTER {
                self.first_cluster = Some(at);
                self.resync_pos = at;
                self.cluster =
                    Some(ClusterState { end: (size != UNKNOWN_SIZE).then(|| self.src.pos.saturating_add(size)), timecode: 0, pos: at });
                break;
            }
            if id == EBML_ID_HEADER || id == ID_SEGMENT {
                break;
            }
            if size == UNKNOWN_SIZE {
                return Err(Fail::Invalid(at, format!("unknown-size element 0x{id:X}")));
            }
            match id {
                ID_INFO | ID_TRACKS | ID_TAGS | ID_SEEKHEAD => {
                    if size > MAX_MASTER {
                        return Err(Fail::Invalid(at, "element too large".into()));
                    }
                    let data = self.src.take(size)?;
                    match id {
                        ID_INFO => {
                            self.parse_info(&data);
                            have_info = true;
                        }
                        ID_TRACKS => tracks_desc = Some(parse_tracks(&data)),
                        ID_TAGS => {
                            raw_tags.extend(parse_tags(&data));
                            have_tags = true;
                        }
                        _ => seekhead.extend(parse_seekhead(&data)),
                    }
                }
                ID_CUES => {
                    // Parsed when needed (FFmpeg defers it too).
                    self.cues_pos = Some(at);
                    self.src.skip(size)?;
                }
                _ => self.src.skip(size)?,
            }
        }

        // A seekable file: what the SeekHead points to past the first Cluster.
        if self.src.seek.is_some() {
            let resume = self.src.pos;
            let mut visited: Vec<u64> = Vec::new();
            let mut i = 0;
            while i < seekhead.len() {
                let (id, rel) = seekhead[i];
                i += 1;
                let pos = self.segment_start.saturating_add(rel);
                let want = match id {
                    ID_INFO => !have_info,
                    ID_TRACKS => tracks_desc.is_none(),
                    ID_TAGS => !have_tags,
                    ID_CUES => self.cues_pos.is_none(),
                    ID_SEEKHEAD => true,
                    _ => false,
                };
                if !want || visited.contains(&pos) || visited.len() > 64 || self.src.len.is_some_and(|l| pos >= l) {
                    continue;
                }
                visited.push(pos);
                if id == ID_CUES {
                    self.cues_pos = Some(pos);
                    continue;
                }
                let r = (|| -> PResult<Option<Vec<u8>>> {
                    self.src.seek_to(pos)?;
                    let (eid, size, _) = self.src.element_header()?;
                    if eid != id || size == UNKNOWN_SIZE || size > MAX_MASTER {
                        return Ok(None);
                    }
                    Ok(Some(self.src.take(size)?))
                })();
                match r {
                    Ok(Some(data)) => match id {
                        ID_INFO => {
                            self.parse_info(&data);
                            have_info = true;
                        }
                        ID_TRACKS => tracks_desc = Some(parse_tracks(&data)),
                        ID_TAGS => {
                            raw_tags.extend(parse_tags(&data));
                            have_tags = true;
                        }
                        _ => seekhead.extend(parse_seekhead(&data)),
                    },
                    Ok(None) => log::warn!("Matroska: SeekHead entry 0x{id:X} points to something else"),
                    Err(e) => log::warn!("Matroska: SeekHead entry 0x{id:X} unreadable: {e:?}"),
                }
            }
            self.src.seek_to(resume)?;
        }
        let Some(tracks_desc) = tracks_desc else {
            return Err(Fail::Invalid(self.segment_start, "no Tracks element".into()));
        };
        self.setup_tracks(tracks_desc, &raw_tags)?;
        self.index = vec![Vec::new(); self.tracks.len()];
        Ok(())
    }

    fn parse_info(&mut self, data: &[u8]) {
        let mut duration = None;
        for (id, v) in children(data) {
            match id {
                ID_TIMECODESCALE => self.time_scale = uint_value(v).unwrap_or(1_000_000),
                ID_DURATION => duration = float_value(v),
                ID_MUXINGAPP => self.muxing_app = string_value(v),
                ID_WRITINGAPP => self.writing_app = string_value(v),
                ID_TITLE => self.title = Some(string_value(v)),
                _ => {}
            }
        }
        if self.time_scale == 0 {
            self.time_scale = 1_000_000;
        }
        self.duration = duration.filter(|d| d.is_finite() && *d > 0.0).map(|d| d * self.time_scale as f64 / 1e9);
        // matroska_read_header: `duration * time_scale * 1000 / AV_TIME_BASE`, truncated
        self.duration_us = duration
            .filter(|d| d.is_finite() && *d > 0.0 && *d < i64::MAX as f64 / self.time_scale as f64)
            .map(|d| (d * self.time_scale as f64 * 1000.0 / 1e6) as i64)
            .filter(|&us| us != 0);
    }

    /// `matroska_parse_tracks`.
    fn setup_tracks(&mut self, descs: Vec<TrackDesc>, raw_tags: &[RawTag]) -> PResult<()> {
        for mut d in descs {
            let ty = d.info.track_type;
            if !matches!(ty, 1 | 2 | 0x11 | 0x21) || d.info.codec_id.is_empty() {
                continue;
            }
            let c0 = d.info.codec_id.as_bytes()[0];
            if (ty == 2 && c0 != b'A') || (ty == 1 && c0 != b'V') || ((ty == 0x11 || ty == 0x21) && c0 != b'D' && c0 != b'S') {
                log::info!("Matroska: inconsistent track type");
                continue;
            }
            if d.sample_rate < 0.0 || d.sample_rate > i32::MAX as f64 || d.sample_rate.is_nan() {
                d.sample_rate = 8000.0;
            }
            if ty == 1 {
                if d.info.default_duration_ns == 0 && d.frame_rate > 0.0 {
                    let dd = 1e9 / d.frame_rate;
                    if dd.is_finite() && dd >= 0.0 && dd < u64::MAX as f64 {
                        d.info.default_duration_ns = dd as u64;
                    }
                }
                let [cl, cr, ct, cb] = d.crop;
                let has_dim = d.pixel_width != 0 || d.pixel_height != 0;
                if cl >= (i32::MAX as u64).saturating_sub(cr)
                    || ct >= (i32::MAX as u64).saturating_sub(cb)
                    || cl + cr >= d.pixel_width.saturating_add(!has_dim as u64)
                    || ct + cb >= d.pixel_height.saturating_add(!has_dim as u64)
                {
                    return Err(Fail::Invalid(self.segment_start, format!("invalid coded dimensions {}x{}", d.pixel_width, d.pixel_height)));
                }
            } else if ty == 2 && d.out_sample_rate == 0.0 {
                d.out_sample_rate = d.sample_rate;
            }

            // matroska_parse_content_encodings
            let mut strip_header = None;
            let mut drop = false;
            if d.encodings.len() > 1 {
                log::error!("Matroska: multiple combined encodings not supported");
            } else if let Some(e) = d.encodings.first() {
                if e.ty != 0 {
                    log::warn!("Matroska: encrypted track {} passed through as it is", d.info.number);
                } else if e.algo == 3 {
                    if e.scope & 2 != 0 && !d.codec_priv.is_empty() {
                        let mut v = e.settings.clone();
                        v.extend_from_slice(&d.codec_priv);
                        d.codec_priv = v;
                    }
                    if e.scope & 1 != 0 && !e.settings.is_empty() {
                        strip_header = Some(e.settings.clone());
                    }
                } else if e.scope & 1 != 0 {
                    if ty == 1 || ty == 2 {
                        return Err(Fail::Invalid(
                            self.segment_start,
                            format!("track {} is compressed (algorithm {}), which is not supported", d.info.number, e.algo),
                        ));
                    }
                    log::warn!("Matroska: dropping compressed track {}", d.info.number);
                    drop = true;
                }
            }

            let mut id = d.info.codec_id.clone();
            let mut codec = codec_from_id(&id);
            if d.time_scale < 0.01 || !d.time_scale.is_finite() {
                log::warn!("Matroska: track TimestampScale too small {}, assuming 1.0", d.time_scale);
                d.time_scale = 1.0;
            }
            let tb_num = self.time_scale as f64 * d.time_scale;
            if tb_num > u32::MAX as f64 {
                return Err(Fail::Invalid(self.segment_start, "TimestampScale too large".into()));
            }
            let (n, dn) = av_reduce(tb_num as i64, 1_000_000_000, i32::MAX as i64);
            let time_base = Rational::new(n.max(1), dn.max(1));
            let codec_delay_tb = rescale_q(d.info.codec_delay_ns.min(i64::MAX as u64) as i64, NS, time_base);

            let mut extradata = d.codec_priv.clone();
            let kind;
            match ty {
                2 => {
                    // mka_parse_audio_codec
                    match codec {
                        // (mka_parse_audio_codec and, for whole numbers stored the other way round, the same.)
                        Codec::PcmS16le if matches!(d.info.bit_depth, 8 | 24 | 32) => (codec, id) = (Codec::Other, if d.info.bit_depth == 8 { "pcm_u8".into() } else { format!("pcm_s{}le", d.info.bit_depth) }),
                        Codec::PcmF32le if d.info.bit_depth == 64 => (codec, id) = (Codec::Other, "pcm_f64le".into()),
                        Codec::Other if id.starts_with("A_PCM/INT/BIG") && matches!(d.info.bit_depth, 8 | 24 | 32) => id = if d.info.bit_depth == 8 { "pcm_u8".into() } else { format!("pcm_s{}be", d.info.bit_depth) },
                        // A WAVEFORMATEX in CodecPrivate (`ff_get_wav_header`): A-law and µ-law, which
                        // are read here.
                        Codec::Other if id == "A_MS/ACM" && extradata.len() >= 16 && matches!(extradata[..2], [6 | 7, 0]) => {
                            id = if extradata[0] == 6 { "pcm_alaw".into() } else { "pcm_mulaw".into() };
                            extradata.clear();
                        }
                        Codec::Aac if extradata.is_empty() => {
                            const RATES: [u32; 13] = [96000, 88200, 64000, 48000, 44100, 32000, 24000, 22050, 16000, 12000, 11025, 8000, 7350];
                            let profile = ["MAIN", "LC", "SSR"].iter().position(|p| id.contains(p)).unwrap_or(3) as u8 + 1;
                            let sri = |sr: f64| RATES.iter().position(|&r| r as f64 == sr).unwrap_or(13) as u8;
                            let s = sri(d.sample_rate);
                            extradata = vec![(profile << 3) | ((s & 0x0E) >> 1), ((s & 1) << 7) | ((d.channels as u8) << 3)];
                            if id.contains("SBR") {
                                let s2 = sri(d.out_sample_rate);
                                extradata.extend_from_slice(&[0x56, 0xE5, 0x80 | (s2 << 3)]);
                            }
                        }
                        Codec::Flac if extradata.len() >= 8 && extradata.starts_with(b"fLaC") => {
                            // matroska_parse_flac: STREAMINFO without "fLaC" and its block header.
                            extradata = extradata[8..].to_vec();
                        }
                        _ => {}
                    }
                    let sample_rate = d.out_sample_rate as u32;
                    if d.info.codec_delay_ns > 0 {
                        let rate = if codec == Codec::Opus { 48000 } else { sample_rate.max(1) as i64 };
                        d.info.initial_padding = rescale_q(d.info.codec_delay_ns.min(i64::MAX as u64) as i64, NS, Rational::new(1, rate));
                    }
                    kind = TrackKind::Audio { sample_rate, channels: d.channels.min(u16::MAX as u64) as u16 };
                }
                1 => {
                    if codec == Codec::Vp9 {
                        // "we don't need any value stored in CodecPrivate"
                        extradata.clear();
                    }
                    let frame_rate = (d.info.default_duration_ns > 0).then(|| {
                        let div = if d.info.default_duration_ns <= i64::MAX as u64 { 1 } else { 2 };
                        let (n, dn) = av_reduce(1_000_000_000 / div, (d.info.default_duration_ns / div as u64) as i64, 30000);
                        Rational::new(n, dn.max(1))
                    });
                    let [cl, cr, ct, cb] = d.crop;
                    let cw = d.pixel_width - cl - cr;
                    let ch = d.pixel_height - ct - cb;
                    if d.display_unit == 0 {
                        if d.display_width == -1 {
                            d.display_width = cw as i64;
                        }
                        if d.display_height == -1 {
                            d.display_height = ch as i64;
                        }
                    }
                    let mut sar = None;
                    if d.display_unit < 4
                        && d.display_width > 0
                        && d.display_height > 0
                        && (ch as i128) < i64::MAX as i128 / d.display_width as i128
                        && (cw as i128) < i64::MAX as i128 / d.display_height as i128
                    {
                        let (n, dn) = av_reduce(ch as i64 * d.display_width, cw as i64 * d.display_height, i32::MAX as i64);
                        if n != 0 && dn != 0 {
                            sar = Some(Rational::new(n, dn));
                        }
                    }
                    let field_order = match d.interlaced {
                        1 => match d.field_order {
                            0 => FieldOrder::Progressive,
                            1 => FieldOrder::Tt,
                            6 => FieldOrder::Bb,
                            9 => FieldOrder::Tb,
                            14 => FieldOrder::Bt,
                            _ => FieldOrder::Unknown,
                        },
                        2 => FieldOrder::Progressive,
                        _ => FieldOrder::Unknown,
                    };
                    let mut v = MkvVideoProps { field_order, sample_aspect_ratio: sar, ..MkvVideoProps::default() };
                    if let Some(c) = d.colour {
                        // mkv_parse_video_color
                        if c.matrix != 3 {
                            v.color_matrix = Some(c.matrix);
                        }
                        if c.primaries != 3 && c.primaries != 0 {
                            v.color_primaries = Some(c.primaries);
                        }
                        if c.transfer != 3 && c.transfer != 0 {
                            v.color_transfer = Some(c.transfer);
                        }
                        if c.range != 0 && c.range <= 2 {
                            v.color_range = Some(c.range);
                        }
                        if c.siting_h != 0 && c.siting_v != 0 && c.siting_h < 3 && c.siting_v < 3 {
                            v.chroma_siting = Some((c.siting_h, c.siting_v));
                        }
                        if c.max_cll != 0 && c.max_fall != 0 {
                            v.content_light = Some((c.max_cll, c.max_fall));
                        }
                    }
                    probe_bitstream_colour(codec, &extradata, &mut v);
                    d.info.video = v;
                    kind = TrackKind::Video {
                        width: d.pixel_width.min(u32::MAX as u64) as u32,
                        height: d.pixel_height.min(u32::MAX as u64) as u32,
                        frame_rate,
                    };
                }
                _ => {
                    codec = Codec::Other;
                    kind = TrackKind::Other;
                }
            }
            let duration = self.duration.map(|s| (s * time_base.den as f64 / time_base.num as f64).round() as i64);
            let uid = d.info.uid;
            for t in raw_tags.iter().filter(|t| t.track_uid == uid && uid != 0) {
                for (k, v) in &t.tags {
                    set_tag(&mut d.info.tags, k, v);
                }
            }
            self.rt.push(TrackRt {
                number: d.info.number,
                time_scale: d.time_scale,
                codec_delay_tb,
                default_duration: d.info.default_duration_ns,
                strip_header,
                drop,
                is_subtitle: ty == 0x11,
                end_timecode: 0,
            });
            self.tracks.push(Track { codec, kind, time_base, extradata, duration, codec_tag: id });
            self.matrices.push(if ty == 1 { projection_matrix(d.projection) } else { None });
            self.infos.push(d.info);
        }
        for t in raw_tags.iter().filter(|t| t.track_uid == 0 && !t.other_target) {
            for (k, v) in &t.tags {
                set_tag(&mut self.tags, k, v);
            }
        }
        Ok(())
    }

    /// The next packet, `None` at the end. Damaged data is skipped (the reader looks for the
    /// next cluster, as FFmpeg does). An input that ends inside an element gives an error once
    /// (after the packets before it), then `None`.
    pub fn read_packet(&mut self) -> Result<Option<Packet>> {
        Ok(self.read_packet_with()?.map(|(p, _)| p))
    }

    /// [`MkvReader::read_packet`] with the block's side data.
    pub fn read_packet_with(&mut self) -> Result<Option<(Packet, BlockExtra)>> {
        loop {
            if let Some(p) = self.queue.pop_front() {
                return Ok(Some(p));
            }
            if self.done {
                return Ok(None);
            }
            match self.step() {
                Ok(()) => {}
                Err(Fail::Eof) => self.done = true,
                Err(Fail::Invalid(pos, msg)) => {
                    log::warn!("Matroska: invalid data at byte {pos} ({msg}), resyncing");
                    match self.resync() {
                        Ok(()) => {}
                        Err(Fail::Io(e)) => {
                            self.done = true;
                            return Err(anyhow::Error::new(e).context("Matroska: read error"));
                        }
                        Err(_) => self.done = true,
                    }
                }
                Err(e) => {
                    self.done = true;
                    return Err(fail_to_anyhow(e));
                }
            }
        }
    }

    /// `matroska_resync`: looks for the next level 1 element.
    fn resync(&mut self) -> PResult<()> {
        if self.src.seek.is_some() && self.resync_pos < self.src.pos {
            self.src.seek_to(self.resync_pos + 1)?;
        } else if self.resync_pos == self.src.pos && !self.src.peek(1)?.is_empty() {
            // The element the last search found is itself damaged: not found again.
            self.src.consume(1);
        }
        self.cluster = None;
        // Treat the segment as of unknown length, not to lose valid data past a bad size.
        self.segment_end = None;
        loop {
            let b = self.src.peek(4)?;
            if b.len() < 4 {
                return Err(Fail::Eof);
            }
            let id = u32::from_be_bytes([b[0], b[1], b[2], b[3]]);
            if matches!(id, ID_INFO | ID_TRACKS | ID_CUES | ID_TAGS | ID_SEEKHEAD | ID_ATTACHMENTS | ID_CLUSTER | ID_CHAPTERS) {
                self.resync_pos = self.src.pos;
                return Ok(());
            }
            self.src.consume(1);
        }
    }

    /// Reads one element (`matroska_parse_cluster`).
    fn step(&mut self) -> PResult<()> {
        if let Some(cl) = &self.cluster
            && let Some(end) = cl.end
            && self.src.pos >= end
        {
            self.cluster = None;
        }
        if let Some(end) = self.segment_end
            && self.src.pos >= end
            && self.cluster.is_none()
        {
            return Err(Fail::Eof);
        }
        let at = self.src.pos;
        let (id, size, _) = self.src.element_header()?;

        if let Some(cl) = &self.cluster {
            let level1 = matches!(
                id,
                ID_CLUSTER | ID_CUES | ID_TAGS | ID_SEEKHEAD | ID_INFO | ID_TRACKS | ID_CHAPTERS | ID_ATTACHMENTS | EBML_ID_HEADER | ID_SEGMENT
            );
            if cl.end.is_none() && level1 {
                // An unknown-size Cluster ends where a level 1 element starts.
                self.cluster = None;
            } else {
                if size == UNKNOWN_SIZE {
                    return Err(Fail::Invalid(at, format!("unknown-size element 0x{id:X} in a Cluster")));
                }
                if let Some(end) = cl.end
                    && self.src.pos.saturating_add(size) > end
                {
                    return Err(Fail::Invalid(at, "element exceeds its Cluster".into()));
                }
                let cluster_pos = cl.pos;
                let tc = cl.timecode;
                match id {
                    ID_CLUSTERTIMECODE => {
                        if size > 8 {
                            return Err(Fail::Invalid(at, "bad cluster timestamp".into()));
                        }
                        let v = self.src.take(size)?;
                        if let Some(cl) = &mut self.cluster {
                            cl.timecode = uint_value(&v).unwrap_or(0);
                        }
                    }
                    ID_SIMPLEBLOCK => {
                        if size > MAX_BIN {
                            return Err(Fail::Invalid(at, "block too large".into()));
                        }
                        let data = self.src.take(size)?;
                        self.parse_block(&data, at, tc, 0, None, cluster_pos, 0)?;
                    }
                    ID_BLOCKGROUP => {
                        if size > MAX_BIN {
                            return Err(Fail::Invalid(at, "block too large".into()));
                        }
                        let data = self.src.take(size)?;
                        let mut block = None;
                        let mut duration = 0u64;
                        let mut refs = 0;
                        let mut discard = 0i64;
                        let mut ch = children(&data);
                        for (cid, v) in ch.by_ref() {
                            match cid {
                                ID_BLOCK => block = Some(v),
                                ID_BLOCKDURATION => duration = uint_value(v).unwrap_or(0),
                                ID_BLOCKREFERENCE => refs += 1,
                                ID_DISCARDPADDING => discard = sint_value(v).unwrap_or(0),
                                _ => {}
                            }
                        }
                        if ch.damaged {
                            return Err(Fail::Invalid(at, "damaged BlockGroup".into()));
                        }
                        if let Some(b) = block
                            && !b.is_empty()
                        {
                            self.parse_block(b, at, tc, duration, Some(refs == 0), cluster_pos, discard)?;
                        }
                    }
                    _ => self.src.skip(size)?,
                }
                return Ok(());
            }
        }

        // Level 1.
        self.resync_pos = at;
        match id {
            ID_CLUSTER => {
                self.cluster =
                    Some(ClusterState { end: (size != UNKNOWN_SIZE).then(|| self.src.pos.saturating_add(size)), timecode: 0, pos: at });
                Ok(())
            }
            EBML_ID_HEADER | ID_SEGMENT => {
                log::info!("Matroska: a second Segment at byte {at} is not read");
                Err(Fail::Eof)
            }
            _ if size == UNKNOWN_SIZE => Err(Fail::Invalid(at, format!("unknown-size element 0x{id:X}"))),
            ID_CUES if !self.cues_parsed && size <= MAX_MASTER => {
                let data = self.src.take(size)?;
                self.cues_pos = Some(at);
                self.add_cues(&data);
                Ok(())
            }
            ID_INFO | ID_TRACKS | ID_CUES | ID_TAGS | ID_SEEKHEAD | ID_ATTACHMENTS | ID_CHAPTERS | EBML_ID_VOID | EBML_ID_CRC32 => {
                self.src.skip(size)
            }
            _ => Err(Fail::Invalid(at, format!("unexpected element 0x{id:X}"))),
        }
    }

    /// `matroska_parse_block` + `matroska_parse_laces` + `matroska_parse_frame`.
    #[allow(clippy::too_many_arguments)]
    fn parse_block(
        &mut self,
        data: &[u8],
        at: u64,
        cluster_time: u64,
        mut block_duration: u64,
        is_keyframe: Option<bool>,
        cluster_pos: u64,
        discard_padding: i64,
    ) -> PResult<()> {
        let (num, n) = read_num(data, 8).ok_or_else(|| Fail::Invalid(at, "bad block track number".into()))?;
        let data = &data[n..];
        let Some(ti) = self.rt.iter().position(|t| t.number == num) else {
            if data.len() < 3 {
                return Err(Fail::Invalid(at, "short block".into()));
            }
            log::debug!("Matroska: block for unknown track {num} ignored");
            return Ok(());
        };
        if data.len() < 3 {
            return Err(Fail::Invalid(at, "short block".into()));
        }
        if self.rt[ti].drop {
            return Ok(());
        }
        let block_time = i16::from_be_bytes([data[0], data[1]]) as i64;
        let flags = data[2];
        let data = &data[3..];
        let mut keyframe = is_keyframe.unwrap_or(flags & 0x80 != 0);
        let tb = self.tracks[ti].time_base;
        let rt = &self.rt[ti];
        let mut timecode = None;
        if block_time >= 0 || cluster_time >= block_time.unsigned_abs() {
            let c = (cluster_time as f64 / rt.time_scale) as u64 as i64;
            let tc = c.wrapping_add(block_time).wrapping_sub(rt.codec_delay_tb);
            if rt.is_subtitle && tc < rt.end_timecode {
                keyframe = false;
            }
            if keyframe {
                add_index(&mut self.index[ti], tc, cluster_pos);
            }
            timecode = Some(tc);
        }
        let rt = &self.rt[ti];
        // A stream nobody wants (AVDISCARD_ALL) doesn't end the skipping: sound then starts
        // with its first packet at or after the keyframe's time.
        if self.skip_to_keyframe && self.no_pictures && self.tracks[ti].is_video() {
            return Ok(());
        }
        if self.skip_to_keyframe && !rt.is_subtitle {
            if timecode.unwrap_or(i64::MIN) < self.skip_to_timecode {
                return Ok(());
            }
            if keyframe {
                self.skip_to_keyframe = false;
            } else {
                log::error!("Matroska: file is broken, keyframes not correctly marked");
                self.skip_to_keyframe = false;
            }
        }

        // matroska_parse_laces
        let lacing = (flags & 0x06) >> 1;
        let mut sizes: Vec<usize> = Vec::new();
        let mut d = data;
        if lacing == 0 {
            sizes.push(d.len());
        } else {
            if d.is_empty() {
                return Err(Fail::Invalid(at, "empty laced block".into()));
            }
            let laces = d[0] as usize + 1;
            d = &d[1..];
            match lacing {
                1 => {
                    // Xiph
                    let mut total = 0usize;
                    for _ in 0..laces - 1 {
                        let mut s = 0usize;
                        loop {
                            if d.len() <= total {
                                return Err(Fail::Invalid(at, "bad Xiph lacing".into()));
                            }
                            let t = d[0] as usize;
                            d = &d[1..];
                            total += t;
                            s += t;
                            if t != 0xff {
                                break;
                            }
                        }
                        sizes.push(s);
                    }
                    if d.len() < total {
                        return Err(Fail::Invalid(at, "bad Xiph lacing".into()));
                    }
                    sizes.push(d.len() - total);
                }
                2 => {
                    // Fixed-size
                    if !d.len().is_multiple_of(laces) {
                        return Err(Fail::Invalid(at, "bad fixed-size lacing".into()));
                    }
                    sizes = vec![d.len() / laces; laces];
                }
                _ => {
                    // EBML
                    let (first, mut off) = read_num(d, 8).ok_or_else(|| Fail::Invalid(at, "bad EBML lacing".into()))?;
                    if first > i32::MAX as u64 {
                        return Err(Fail::Invalid(at, "bad EBML lacing".into()));
                    }
                    let mut total = first;
                    sizes.push(first as usize);
                    for _ in 1..laces.saturating_sub(1) {
                        let (delta, r) =
                            read_signed_num(&d[off..]).ok_or_else(|| Fail::Invalid(at, "bad EBML lacing".into()))?;
                        let s = *sizes.last().unwrap_or(&0) as i64 + delta;
                        if s < 0 || s > i32::MAX as i64 {
                            return Err(Fail::Invalid(at, "bad EBML lacing".into()));
                        }
                        sizes.push(s as usize);
                        total += s as u64;
                        off += r;
                    }
                    d = &d[off..];
                    if (d.len() as u64) < total {
                        return Err(Fail::Invalid(at, "bad EBML lacing".into()));
                    }
                    if laces > 1 {
                        sizes.push(d.len() - total as usize);
                    } else {
                        sizes = vec![d.len()];
                    }
                }
            }
        }
        let laces = sizes.len() as u64;
        let rt = &self.rt[ti];
        if block_duration == 0 && rt.default_duration != 0 {
            block_duration = rescale_q((rt.default_duration.saturating_mul(laces)).min(i64::MAX as u64) as i64, NS, tb).max(0) as u64;
        }
        block_duration = block_duration.min(i64::MAX as u64);
        if let Some(tc) = timecode {
            let rt = &mut self.rt[ti];
            rt.end_timecode = rt.end_timecode.max(tc.saturating_add(block_duration as i64));
        }
        let strip = self.rt[ti].strip_header.clone();
        let codec = self.tracks[ti].codec;
        let (sample_rate, channels) = match self.tracks[ti].kind {
            TrackKind::Audio { sample_rate, channels } => (sample_rate, channels as usize),
            _ => (0, 0),
        };
        let pcm_frame_bytes = match codec {
            Codec::PcmS16le => Some(2 * channels),
            Codec::PcmF32le => Some(4 * channels),
            Codec::Other => crate::audio::pcm::Pcm::new(crate::remux::codec_name(&self.tracks[ti]), sample_rate, channels as u16).map(|p| p.frame()),
            _ => None,
        }
        .filter(|&b| b > 0 && sample_rate > 0);
        let bd = block_duration as i128;
        for (k, &s) in sizes.iter().enumerate() {
            let k = k as i128;
            let lace_duration = (bd * (k + 1) / laces as i128 - bd * k / laces as i128) as i64;
            let frame = &d[..s];
            d = &d[s..];
            let out = match &strip {
                Some(h) => [h.as_slice(), frame].concat(),
                None => frame.to_vec(),
            };
            if !out.is_empty() {
                let mut duration = lace_duration;
                if duration == 0
                    && let Some(bps) = pcm_frame_bytes
                {
                    // What FFmpeg's generic code gives a PCM packet (av_get_audio_frame_duration).
                    duration = rescale_q((out.len() / bps) as i64, Rational::new(1, sample_rate.max(1) as i64), tb);
                } else if duration == 0
                    && codec == Codec::Opus
                    && let Some(samples) = opus_packet_duration(&out)
                {
                    // What FFmpeg's Opus parser gives a packet without a duration.
                    duration = rescale_q(samples, Rational::new(1, 48000), tb);
                }
                let mut extra = BlockExtra::default();
                if discard_padding != 0 && sample_rate > 0 {
                    extra.discard_padding = rescale_q(discard_padding, NS, Rational::new(1, sample_rate as i64));
                }
                let pts = timecode.unwrap_or(0);
                self.queue.push_back((Packet { track: ti, pts, dts: pts, duration, keyframe, data: out }, extra));
            }
            if let Some(tc) = timecode {
                timecode = (lace_duration != 0).then_some(tc.saturating_add(lace_duration));
            }
        }
        Ok(())
    }

    fn add_cues(&mut self, data: &[u8]) {
        self.cues_parsed = true;
        // matroska_add_index_entries: fewer than two CuePoints (an audio-only file has one)
        // or an implausible second CueTime and the Cues are not used
        let points: Vec<&[u8]> = children(data).filter(|(id, _)| *id == ID_POINTENTRY).map(|(_, v)| v).collect();
        if points.len() < 2 {
            return;
        }
        let second = children(points[1]).find(|(id, _)| *id == ID_CUETIME).and_then(|(_, v)| uint_value(v)).unwrap_or(0);
        if second as f64 > 1e14 / self.time_scale as f64 {
            log::warn!("Matroska: dropping apparently-broken index");
            return;
        }
        for v in points {
            let mut time = None;
            let mut positions = Vec::new();
            for (cid, cv) in children(v) {
                match cid {
                    ID_CUETIME => time = uint_value(cv),
                    ID_CUETRACKPOSITION => {
                        let mut track = None;
                        let mut pos = None;
                        for (pid, pv) in children(cv) {
                            match pid {
                                ID_CUETRACK => track = uint_value(pv),
                                ID_CUECLUSTERPOSITION => pos = uint_value(pv),
                                _ => {}
                            }
                        }
                        if let (Some(t), Some(p)) = (track, pos) {
                            positions.push((t, p));
                        }
                    }
                    _ => {}
                }
            }
            let Some(time) = time else { continue };
            for (t, p) in positions {
                if let Some(ti) = self.rt.iter().position(|r| r.number == t) {
                    let ts = (time as f64 / self.rt[ti].time_scale) as i64;
                    let pos = self.segment_start.saturating_add(p);
                    add_index(&mut self.index[ti], ts, pos);
                }
            }
        }
    }

    fn parse_cues_now(&mut self) -> PResult<()> {
        if self.cues_parsed {
            return Ok(());
        }
        self.cues_parsed = true;
        let Some(pos) = self.cues_pos else { return Ok(()) };
        let resume = self.src.pos;
        let r = (|| -> PResult<Option<Vec<u8>>> {
            self.src.seek_to(pos)?;
            let (id, size, _) = self.src.element_header()?;
            if id != ID_CUES || size == UNKNOWN_SIZE || size > MAX_MASTER {
                return Ok(None);
            }
            Ok(Some(self.src.take(size)?))
        })();
        match r {
            Ok(Some(d)) => self.add_cues(&d),
            Ok(None) => log::warn!("Matroska: no Cues where the SeekHead says"),
            Err(e) => log::warn!("Matroska: Cues unreadable: {e:?}"),
        }
        self.src.seek_to(resume)?;
        Ok(())
    }

    /// Goes to the keyframe at or before `secs` of the first video track (else the first
    /// track), found in the Cues or else by reading on through the clusters
    /// (`matroska_read_seek` with `AVSEEK_FLAG_BACKWARD`). Packets of every track before that
    /// keyframe's time are skipped.
    pub fn seek(&mut self, secs: f64) -> Result<()> {
        if self.src.seek.is_none() {
            bail!("Matroska: cannot seek in a stream");
        }
        if self.tracks.is_empty() {
            bail!("Matroska: no tracks");
        }
        self.parse_cues_now().map_err(fail_to_anyhow)?;
        let si = self.tracks.iter().position(|t| t.is_video()).unwrap_or(0);
        let tb = self.tracks[si].time_base;
        let mut target = (secs.max(0.0) * tb.den as f64 / tb.num as f64).round() as i64;
        let Some(first) = self.first_cluster else {
            self.queue.clear();
            self.done = true;
            return Ok(());
        };
        let search = |idx: &[(i64, u64)], ts: i64| -> Option<usize> { idx.iter().rposition(|e| e.0 <= ts) };
        if let Some(e) = self.index[si].first() {
            target = target.max(e.0);
        }
        let mut found = search(&self.index[si], target);
        if found.is_none() || found == Some(self.index[si].len().saturating_sub(1)) {
            // Read on from the last keyframe known (or the first cluster) to index more.
            let from = self.index[si].last().map(|e| e.1).unwrap_or(first);
            self.reset_to(from).map_err(fail_to_anyhow)?;
            loop {
                self.queue.clear();
                let i = search(&self.index[si], target);
                if i.is_some() && i != Some(self.index[si].len() - 1) {
                    break;
                }
                match self.step() {
                    Ok(()) => {}
                    Err(Fail::Invalid(..)) => {
                        if self.resync().is_err() {
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
            self.queue.clear();
            if let Some(e) = self.index[si].first() {
                target = target.max(e.0);
            }
            found = search(&self.index[si], target);
        }
        for rt in &mut self.rt {
            rt.end_timecode = 0;
        }
        match found {
            Some(i) => {
                let (ts, pos) = self.index[si][i];
                self.reset_to(pos).map_err(fail_to_anyhow)?;
                self.skip_to_keyframe = true;
                self.skip_to_timecode = ts;
            }
            None => self.reset_to(first).map_err(fail_to_anyhow)?,
        }
        Ok(())
    }

    /// A file copied from an MP4 may call MP2 MP3, as both have one number there. The first frame's
    /// header tells them apart, as for FFmpeg's parser. (The codec stays, which is how both are
    /// written; see [`crate::decode::is_mp2`].)
    pub fn telling_mp2(mut self) -> Result<Self> {
        let Some(track) = self.tracks.iter().position(|t| t.codec == Codec::Mp3).filter(|_| self.src.seek.is_some()) else { return Ok(self) };
        for _ in 0..256 {
            // (What is broken here is told when it is read.)
            let Ok(Some(p)) = self.read_packet() else { break };
            if p.track == track {
                // (Those a cut left broken don't tell.)
                let Some(two) = super::mp4::layer_two(&p.data) else { continue };
                if two {
                    self.tracks[track].codec_tag = "mp2 ".into();
                }
                break;
            }
        }
        self.rewind()?;
        Ok(self)
    }

    /// To the first packet of the file, also those before its first keyframe, which FFmpeg's
    /// seeking leaves out.
    pub fn rewind(&mut self) -> Result<()> {
        if self.src.seek.is_none() {
            bail!("Matroska: cannot seek in a stream");
        }
        self.rt.iter_mut().for_each(|rt| rt.end_timecode = 0);
        match self.first_cluster {
            Some(first) => self.reset_to(first).map_err(fail_to_anyhow),
            None => {
                self.queue.clear();
                self.done = true;
                Ok(())
            }
        }
    }

    /// Only the sound is used, so seek as FFmpeg does when no output takes the pictures.
    pub fn no_pictures(&mut self) {
        self.no_pictures = true;
    }

    fn reset_to(&mut self, pos: u64) -> PResult<()> {
        self.queue.clear();
        self.cluster = None;
        self.done = false;
        self.skip_to_keyframe = false;
        self.src.seek_to(pos)?;
        self.resync_pos = pos;
        Ok(())
    }
}

/// The colour values FFmpeg's decoder or parser exports while probing a stream
/// (`avformat_find_stream_info`), which then win over the container's: H.264 from the SPS VUI
/// (libavcodec/h264_slice.c `h264_init_ps`), AV1 from the sequence header
/// (libavcodec/av1_parser.c).
fn probe_bitstream_colour(codec: Codec, extradata: &[u8], v: &mut MkvVideoProps) {
    match codec {
        Codec::H264 => {
            let Some(vui) = h264_sps_vui(extradata) else { return };
            if let Some(full) = vui.full_range {
                v.color_range = Some(if full { 2 } else { 1 });
                if let Some([cp, tc, mc]) = vui.colour {
                    v.color_primaries = Some(cp);
                    v.color_transfer = Some(tc);
                    v.color_matrix = Some(mc);
                }
            }
            // av_chroma_location_enum_to_pos, then matroskaenc's (pos >> 7) + 1.
            v.chroma_siting = match vui.chroma_location {
                1 => Some((1, 2)),
                2 => Some((2, 2)),
                3 => Some((1, 1)),
                4 => Some((2, 1)),
                _ => None,
            };
        }
        Codec::Hevc => {
            // libavcodec/hevc/hevcdec.c export_stream_params; demux.c parameters_from_context
            // keeps the values the container signals, so these only fill the gaps
            let Some(vui) = hevc_sps_vui(extradata) else { return };
            if v.color_range.is_none() {
                v.color_range = Some(if vui.full_range == Some(true) { 2 } else { 1 });
            }
            if let Some([cp, tc, mc]) = vui.colour {
                v.color_primaries = v.color_primaries.or(Some(cp).filter(|&x| x != 2));
                v.color_transfer = v.color_transfer.or(Some(tc).filter(|&x| x != 2));
                v.color_matrix = v.color_matrix.or(Some(mc).filter(|&x| x != 2));
            }
            if v.chroma_siting.is_some() {
                return;
            }
            let loc = if vui.chroma_format_idc != 1 {
                0
            } else {
                match vui.chroma_loc_top {
                    Some(t) if t <= 5 => t + 1,
                    Some(_) => 0,
                    None => 1, // AVCHROMA_LOC_LEFT
                }
            };
            v.chroma_siting = match loc {
                1 => Some((1, 2)),
                2 => Some((2, 2)),
                3 => Some((1, 1)),
                4 => Some((2, 1)),
                _ => None,
            };
        }
        Codec::Av1 => {
            if let Some([cp, tc, mc, range]) = av1_color_from_av1c(extradata) {
                v.color_primaries = Some(cp);
                v.color_transfer = Some(tc);
                v.color_matrix = Some(mc);
                v.color_range = Some(range);
            }
        }
        _ => {}
    }
}

/// What the HEVC SPS VUI says about colour (libavcodec/hevc/ps.c, h2645_vui.c).
struct HevcVui {
    chroma_format_idc: u32,
    full_range: Option<bool>,
    colour: Option<[u64; 3]>,
    chroma_loc_top: Option<u32>,
}

/// A bit reader over an RBSP for the HEVC SPS walk.
struct HevcBits<'a> {
    d: &'a [u8],
    pos: usize,
}

impl HevcBits<'_> {
    fn u(&mut self, n: u32) -> Option<u32> {
        let mut v = 0u32;
        for _ in 0..n {
            let b = (*self.d.get(self.pos / 8)? >> (7 - self.pos % 8)) & 1;
            self.pos += 1;
            v = (v << 1) | b as u32;
        }
        Some(v)
    }

    fn skip(&mut self, n: usize) -> Option<()> {
        self.pos += n;
        (self.pos <= self.d.len() * 8).then_some(())
    }

    fn ue(&mut self) -> Option<u32> {
        let mut lz = 0;
        while self.u(1)? == 0 {
            lz += 1;
            if lz > 31 {
                return None;
            }
        }
        Some(((1u64 << lz) - 1 + self.u(lz)? as u64).min(u32::MAX as u64) as u32)
    }

    fn se(&mut self) -> Option<i64> {
        let v = self.ue()? as i64;
        Some(if v & 1 != 0 { (v + 1) / 2 } else { -(v / 2) })
    }
}

/// The VUI colour fields of the first SPS in an hvcC (`ff_hevc_parse_sps`).
fn hevc_sps_vui(hvcc: &[u8]) -> Option<HevcVui> {
    if hvcc.len() < 23 || hvcc[0] != 1 {
        return None;
    }
    let mut pos = 23;
    let mut sps = None;
    'arrays: for _ in 0..hvcc[22] {
        let ty = *hvcc.get(pos)? & 0x3f;
        let count = u16::from_be_bytes([*hvcc.get(pos + 1)?, *hvcc.get(pos + 2)?]) as usize;
        pos += 3;
        for _ in 0..count {
            let len = u16::from_be_bytes([*hvcc.get(pos)?, *hvcc.get(pos + 1)?]) as usize;
            let nal = hvcc.get(pos + 2..pos + 2 + len)?;
            pos += 2 + len;
            if ty == 33 {
                sps = Some(nal);
                break 'arrays;
            }
        }
    }
    let nal = sps?;
    let mut rbsp = Vec::with_capacity(nal.len());
    let mut zeros = 0;
    for &b in nal.iter().skip(2) {
        if zeros >= 2 && b == 3 {
            zeros = 0;
            continue;
        }
        zeros = if b == 0 { zeros + 1 } else { 0 };
        rbsp.push(b);
    }
    let g = &mut HevcBits { d: &rbsp, pos: 0 };
    g.skip(4)?;
    let max_sub_layers = g.u(3)? as usize + 1;
    g.skip(1)?;
    // profile_tier_level
    g.skip(96)?;
    let mut sub = [(false, false); 8];
    for s in sub.iter_mut().take(max_sub_layers - 1) {
        *s = (g.u(1)? != 0, g.u(1)? != 0);
    }
    if max_sub_layers > 1 {
        g.skip(2 * (9 - max_sub_layers))?;
    }
    for &(profile, level) in sub.iter().take(max_sub_layers - 1) {
        if profile {
            g.skip(88)?;
        }
        if level {
            g.skip(8)?;
        }
    }
    g.ue()?;
    let chroma_format_idc = g.ue()?;
    if chroma_format_idc == 3 {
        g.skip(1)?;
    }
    g.ue()?;
    g.ue()?;
    if g.u(1)? != 0 {
        for _ in 0..4 {
            g.ue()?;
        }
    }
    g.ue()?;
    g.ue()?;
    let log2_max_poc_lsb = g.ue()?.checked_add(4)?;
    if log2_max_poc_lsb > 16 {
        return None;
    }
    let present = g.u(1)? != 0;
    for _ in if present { 0 } else { max_sub_layers - 1 }..max_sub_layers {
        g.ue()?;
        g.ue()?;
        g.ue()?;
    }
    for _ in 0..6 {
        g.ue()?;
    }
    if g.u(1)? != 0 && g.u(1)? != 0 {
        // scaling_list_data
        for size_id in 0..4u32 {
            let step = if size_id == 3 { 3 } else { 1 };
            for _ in (0..6).step_by(step) {
                if g.u(1)? == 0 {
                    g.ue()?;
                } else {
                    let coefs = 64.min(1 << (4 + (size_id << 1)));
                    if size_id > 1 {
                        g.se()?;
                    }
                    for _ in 0..coefs {
                        g.se()?;
                    }
                }
            }
        }
    }
    g.skip(2)?; // amp, sao
    if g.u(1)? != 0 {
        g.skip(8)?;
        g.ue()?;
        g.ue()?;
        g.skip(1)?;
    }
    // st_ref_pic_set: only the number of pictures of each set matters for the next ones
    let num_sets = g.ue()? as usize;
    if num_sets > 64 {
        return None;
    }
    let mut counts: Vec<u32> = Vec::with_capacity(num_sets);
    for i in 0..num_sets {
        let inter = i != 0 && g.u(1)? != 0;
        if inter {
            g.skip(1)?;
            g.ue()?;
            let refc = counts[i - 1];
            let mut n = 0;
            for _ in 0..=refc {
                let used = g.u(1)? != 0;
                let use_delta = if used { true } else { g.u(1)? != 0 };
                n += use_delta as u32;
            }
            counts.push(n);
        } else {
            let neg = g.ue()?;
            let posn = g.ue()?;
            if neg > 16 || posn > 16 {
                return None;
            }
            for _ in 0..neg + posn {
                g.ue()?;
                g.skip(1)?;
            }
            counts.push(neg + posn);
        }
    }
    if g.u(1)? != 0 {
        let n = g.ue()?;
        if n > 32 {
            return None;
        }
        for _ in 0..n {
            g.skip(log2_max_poc_lsb as usize + 1)?;
        }
    }
    g.skip(2)?; // temporal mvp, strong intra smoothing
    let mut vui = HevcVui { chroma_format_idc, full_range: None, colour: None, chroma_loc_top: None };
    if g.u(1)? == 0 {
        return Some(vui);
    }
    if g.u(1)? != 0 && g.u(8)? == 255 {
        g.skip(32)?;
    }
    if g.u(1)? != 0 {
        g.skip(1)?;
    }
    if g.u(1)? != 0 {
        g.skip(3)?;
        vui.full_range = Some(g.u(1)? != 0);
        if g.u(1)? != 0 {
            vui.colour = Some([g.u(8)? as u64, g.u(8)? as u64, g.u(8)? as u64]);
        }
    }
    if g.u(1)? != 0 {
        vui.chroma_loc_top = Some(g.ue()?);
        g.ue()?;
    }
    Some(vui)
}

struct H264Vui {
    /// video_full_range_flag when video_signal_type_present_flag.
    full_range: Option<bool>,
    colour: Option<[u64; 3]>,
    /// AVChromaLocation (0 unspecified, 1 left...).
    chroma_location: u32,
}

fn ue(gb: &mut BitReader) -> Option<u32> {
    let mut lz = 0;
    while gb.bits(1)? == 0 {
        lz += 1;
        if lz > 31 {
            return None;
        }
    }
    Some(((1u64 << lz) - 1 + gb.bits(lz)? as u64).min(u32::MAX as u64) as u32)
}

fn se(gb: &mut BitReader) -> Option<i64> {
    let v = ue(gb)? as i64;
    Some(if v & 1 != 0 { (v + 1) / 2 } else { -(v / 2) })
}

/// The VUI of the first SPS of an avcC (libavcodec/h264_ps.c
/// `ff_h264_decode_seq_parameter_set`, libavcodec/h2645_vui.c).
fn h264_sps_vui(avcc: &[u8]) -> Option<H264Vui> {
    if avcc.len() < 8 || avcc[0] != 1 || avcc[5] & 0x1F == 0 {
        return None;
    }
    let len = u16::from_be_bytes([avcc[6], avcc[7]]) as usize;
    let nal = avcc.get(8..8 + len)?;
    if nal.first()? & 0x1F != 7 {
        return None;
    }
    // Emulation prevention bytes out.
    let mut rbsp = Vec::with_capacity(nal.len());
    let mut zeros = 0;
    for &b in &nal[1..] {
        if zeros >= 2 && b == 3 {
            zeros = 0;
            continue;
        }
        zeros = if b == 0 { zeros + 1 } else { 0 };
        rbsp.push(b);
    }
    let gb = &mut BitReader::new(&rbsp);
    let profile = gb.bits(8)?;
    gb.skip(16)?;
    ue(gb)?;
    if matches!(profile, 100 | 110 | 122 | 244 | 44 | 83 | 86 | 118 | 128 | 138 | 139 | 134 | 135) {
        let chroma_format = ue(gb)?;
        if chroma_format == 3 {
            gb.skip(1)?;
        }
        ue(gb)?;
        ue(gb)?;
        gb.skip(1)?;
        if gb.bits(1)? != 0 {
            for i in 0..if chroma_format != 3 { 8 } else { 12 } {
                if gb.bits(1)? != 0 {
                    let size = if i < 6 { 16 } else { 64 };
                    let (mut last, mut next) = (8i64, 8i64);
                    for _ in 0..size {
                        if next != 0 {
                            next = (last + se(gb)? + 256).rem_euclid(256);
                        }
                        if next != 0 {
                            last = next;
                        }
                    }
                }
            }
        }
    }
    ue(gb)?;
    match ue(gb)? {
        0 => {
            ue(gb)?;
        }
        1 => {
            gb.skip(1)?;
            se(gb)?;
            se(gb)?;
            for _ in 0..ue(gb)?.min(256) {
                se(gb)?;
            }
        }
        _ => {}
    }
    ue(gb)?;
    gb.skip(1)?;
    ue(gb)?;
    ue(gb)?;
    if gb.bits(1)? == 0 {
        gb.skip(1)?;
    }
    gb.skip(1)?;
    if gb.bits(1)? != 0 {
        for _ in 0..4 {
            ue(gb)?;
        }
    }
    let mut vui = H264Vui { full_range: None, colour: None, chroma_location: 0 };
    if gb.bits(1)? == 0 {
        return Some(vui);
    }
    if gb.bits(1)? != 0 && gb.bits(8)? == 255 {
        gb.skip(32)?;
    }
    if gb.bits(1)? != 0 {
        gb.skip(1)?;
    }
    if gb.bits(1)? != 0 {
        gb.skip(3)?;
        vui.full_range = Some(gb.bits(1)? != 0);
        if gb.bits(1)? != 0 {
            vui.colour = Some([gb.bits(8)? as u64, gb.bits(8)? as u64, gb.bits(8)? as u64]);
        }
    }
    vui.chroma_location = if gb.bits(1)? != 0 {
        let top = ue(gb)?;
        ue(gb)?;
        if top <= 5 { top + 1 } else { 0 }
    } else {
        1
    };
    Some(vui)
}

fn add_index(idx: &mut Vec<(i64, u64)>, ts: i64, pos: u64) {
    match idx.binary_search_by(|e| e.0.cmp(&ts)) {
        Ok(i) => idx[i].1 = idx[i].1.min(pos),
        Err(i) => idx.insert(i, (ts, pos)),
    }
}

fn set_tag(tags: &mut Vec<(String, String)>, k: &str, v: &str) {
    if let Some(e) = tags.iter_mut().find(|(ek, _)| ek.eq_ignore_ascii_case(k)) {
        e.1 = v.to_string();
    } else {
        tags.push((k.to_string(), v.to_string()));
    }
}

/// The codec of a CodecID (prefix match, as with `ff_mkv_codec_tags`).
fn codec_from_id(id: &str) -> Codec {
    const TAGS: &[(&str, Codec)] = &[
        ("A_AAC", Codec::Aac),
        ("A_FLAC", Codec::Flac),
        ("A_MPEG/L3", Codec::Mp3),
        ("A_OPUS", Codec::Opus),
        ("A_PCM/FLOAT/IEEE", Codec::PcmF32le),
        ("A_PCM/INT/LIT", Codec::PcmS16le),
        ("A_VORBIS", Codec::Vorbis),
        ("V_AV1", Codec::Av1),
        ("V_MPEG4/ISO/AVC", Codec::H264),
        ("V_MPEGH/ISO/HEVC", Codec::Hevc),
        ("V_VP8", Codec::Vp8),
        ("V_VP9", Codec::Vp9),
    ];
    TAGS.iter().find(|(p, _)| id.starts_with(p)).map(|&(_, c)| c).unwrap_or(Codec::Other)
}

fn parse_seekhead(data: &[u8]) -> Vec<(u32, u64)> {
    let mut out = Vec::new();
    for (id, v) in children(data) {
        if id != ID_SEEKENTRY {
            continue;
        }
        let mut sid = None;
        let mut pos = None;
        for (cid, cv) in children(v) {
            match cid {
                ID_SEEKID => sid = uint_value(cv),
                ID_SEEKPOSITION => pos = uint_value(cv),
                _ => {}
            }
        }
        if let (Some(s), Some(p)) = (sid, pos)
            && s <= u32::MAX as u64
        {
            out.push((s as u32, p));
        }
    }
    out
}

struct RawTag {
    track_uid: u64,
    /// Targets a chapter or an attachment.
    other_target: bool,
    tags: Vec<(String, String)>,
}

fn parse_tags(data: &[u8]) -> Vec<RawTag> {
    let mut out = Vec::new();
    for (id, v) in children(data) {
        if id != ID_TAG {
            continue;
        }
        let mut t = RawTag { track_uid: 0, other_target: false, tags: Vec::new() };
        for (cid, cv) in children(v) {
            match cid {
                ID_TAGTARGETS => {
                    for (tid, tv) in children(cv) {
                        match tid {
                            ID_TAGTARGETS_TRACKUID => t.track_uid = uint_value(tv).unwrap_or(0),
                            0x63C4 | 0x63C6 if uint_value(tv).unwrap_or(0) != 0 => t.other_target = true,
                            _ => {}
                        }
                    }
                }
                ID_SIMPLETAG => convert_simpletag(cv, None, &mut t.tags),
                _ => {}
            }
        }
        out.push(t);
    }
    out
}

/// `matroska_convert_tag`.
fn convert_simpletag(data: &[u8], prefix: Option<&str>, out: &mut Vec<(String, String)>) {
    convert_simpletag_inner(data, prefix, out, 0);
}

fn convert_simpletag_inner(data: &[u8], prefix: Option<&str>, out: &mut Vec<(String, String)>, depth: usize) {
    const MAX_DEPTH: usize = 16;
    const MAX_TAGS: usize = 10_000;
    if depth >= MAX_DEPTH || out.len() >= MAX_TAGS {
        return;
    }
    let mut name = None;
    let mut string = String::new();
    let mut lang = "und".to_string();
    let mut def = 0;
    let mut subs = Vec::new();
    for (id, v) in children(data) {
        match id {
            ID_TAGNAME => name = Some(string_value(v)),
            ID_TAGSTRING => string = string_value(v),
            ID_TAGLANG => lang = string_value(v),
            0x4484 | 0x44B4 => def = uint_value(v).unwrap_or(0),
            ID_SIMPLETAG => subs.push(v),
            _ => {}
        }
    }
    let Some(name) = name else {
        log::warn!("Matroska: skipping a tag with no TagName");
        return;
    };
    let lang = (lang != "und").then_some(lang);
    let key = match prefix {
        Some(p) => format!("{p}/{name}"),
        None => name,
    };
    if def != 0 || lang.is_none() {
        set_tag(out, &key, &string);
        for s in &subs {
            if out.len() >= MAX_TAGS {
                return;
            }
            convert_simpletag_inner(s, Some(&key), out, depth + 1);
        }
    }
    if let Some(l) = lang {
        let k = format!("{key}-{l}");
        set_tag(out, &k, &string);
        for s in &subs {
            if out.len() >= MAX_TAGS {
                return;
            }
            convert_simpletag_inner(s, Some(&k), out, depth + 1);
        }
    }
}

fn parse_tracks(data: &[u8]) -> Vec<TrackDesc> {
    let mut out = Vec::new();
    for (id, v) in children(data) {
        if id != ID_TRACKENTRY {
            continue;
        }
        let mut d = TrackDesc {
            info: MkvTrackInfo { language: "eng".into(), default: true, ..Default::default() },
            codec_priv: Vec::new(),
            time_scale: 1.0,
            pixel_width: 0,
            pixel_height: 0,
            display_width: -1,
            display_height: -1,
            display_unit: 0,
            crop: [0; 4],
            projection: (0, false, 0.0, 0.0, 0.0),
            frame_rate: 0.0,
            interlaced: 0,
            field_order: 2,
            colour: None,
            sample_rate: 8000.0,
            out_sample_rate: 0.0,
            channels: 1,
            encodings: Vec::new(),
        };
        for (cid, cv) in children(v) {
            match cid {
                ID_TRACKNUMBER => d.info.number = uint_value(cv).unwrap_or(0),
                ID_TRACKUID => d.info.uid = uint_value(cv).unwrap_or(0),
                ID_TRACKTYPE => d.info.track_type = uint_value(cv).unwrap_or(0),
                ID_CODECID => d.info.codec_id = string_value(cv),
                ID_CODECPRIVATE => d.codec_priv = cv.to_vec(),
                ID_CODECDELAY => d.info.codec_delay_ns = uint_value(cv).unwrap_or(0),
                ID_SEEKPREROLL => d.info.seek_preroll_ns = uint_value(cv).unwrap_or(0),
                ID_TRACKNAME => d.info.name = Some(string_value(cv)),
                ID_TRACKLANGUAGE => d.info.language = string_value(cv),
                ID_TRACKFLAGDEFAULT => d.info.default = uint_value(cv).unwrap_or(1) != 0,
                ID_TRACKFLAGFORCED => d.info.forced = uint_value(cv).unwrap_or(0) != 0,
                ID_TRACKDEFAULTDURATION => d.info.default_duration_ns = uint_value(cv).unwrap_or(0),
                ID_TRACKTIMECODESCALE => d.time_scale = float_value(cv).unwrap_or(1.0),
                ID_TRACKVIDEO => {
                    for (vid, vv) in children(cv) {
                        let u = || uint_value(vv).unwrap_or(0);
                        match vid {
                            ID_VIDEOPIXELWIDTH => d.pixel_width = u(),
                            ID_VIDEOPIXELHEIGHT => d.pixel_height = u(),
                            ID_VIDEODISPLAYWIDTH => d.display_width = u().min(i64::MAX as u64) as i64,
                            ID_VIDEODISPLAYHEIGHT => d.display_height = u().min(i64::MAX as u64) as i64,
                            ID_VIDEODISPLAYUNIT => d.display_unit = u(),
                            ID_VIDEOPIXELCROPL => d.crop[0] = u(),
                            ID_VIDEOPIXELCROPR => d.crop[1] = u(),
                            ID_VIDEOPIXELCROPT => d.crop[2] = u(),
                            ID_VIDEOPIXELCROPB => d.crop[3] = u(),
                            ID_VIDEOFRAMERATE => d.frame_rate = float_value(vv).unwrap_or(0.0),
                            ID_VIDEOFLAGINTERLACED => d.interlaced = u(),
                            ID_VIDEOFIELDORDER => d.field_order = u(),
                            ID_VIDEOPROJECTION => {
                                d.projection = (0, false, 0.0, 0.0, 0.0);
                                for (pid, pv) in children(vv) {
                                    match pid {
                                        ID_VIDEOPROJECTIONTYPE => d.projection.0 = uint_value(pv).unwrap_or(0),
                                        ID_VIDEOPROJECTIONPRIVATE => d.projection.1 = true,
                                        ID_VIDEOPROJECTIONPOSEYAW => d.projection.2 = float_value(pv).unwrap_or(0.0),
                                        ID_VIDEOPROJECTIONPOSEPITCH => d.projection.3 = float_value(pv).unwrap_or(0.0),
                                        ID_VIDEOPROJECTIONPOSEROLL => d.projection.4 = float_value(pv).unwrap_or(0.0),
                                        _ => {}
                                    }
                                }
                            }
                            ID_VIDEOCOLOR if d.colour.is_none() => {
                                let mut c = Colour::default();
                                for (kid, kv) in children(vv) {
                                    let u = uint_value(kv).unwrap_or(0);
                                    match kid {
                                        ID_VIDEOCOLORMATRIXCOEFF => c.matrix = u,
                                        ID_VIDEOCOLORRANGE => c.range = u,
                                        ID_VIDEOCOLORTRANSFERCHARACTERISTICS => c.transfer = u,
                                        ID_VIDEOCOLORPRIMARIES => c.primaries = u,
                                        ID_VIDEOCOLORCHROMASITINGHORZ => c.siting_h = u,
                                        ID_VIDEOCOLORCHROMASITINGVERT => c.siting_v = u,
                                        ID_VIDEOCOLORMAXCLL => c.max_cll = u,
                                        ID_VIDEOCOLORMAXFALL => c.max_fall = u,
                                        _ => {}
                                    }
                                }
                                d.colour = Some(c);
                            }
                            _ => {}
                        }
                    }
                }
                ID_TRACKAUDIO => {
                    for (aid, av) in children(cv) {
                        match aid {
                            ID_AUDIOSAMPLINGFREQ => d.sample_rate = float_value(av).unwrap_or(8000.0),
                            ID_AUDIOOUTSAMPLINGFREQ => d.out_sample_rate = float_value(av).unwrap_or(0.0),
                            ID_AUDIOBITDEPTH => d.info.bit_depth = uint_value(av).unwrap_or(0),
                            ID_AUDIOCHANNELS => d.channels = uint_value(av).unwrap_or(1),
                            _ => {}
                        }
                    }
                }
                ID_TRACKCONTENTENCODINGS => {
                    for (eid, ev) in children(cv) {
                        if eid != ID_TRACKCONTENTENCODING {
                            continue;
                        }
                        let mut e = Encoding { scope: 1, ty: 0, algo: 0, settings: Vec::new() };
                        for (kid, kv) in children(ev) {
                            match kid {
                                ID_ENCODINGSCOPE => e.scope = uint_value(kv).unwrap_or(1),
                                ID_ENCODINGTYPE => e.ty = uint_value(kv).unwrap_or(0),
                                ID_ENCODINGCOMPRESSION => {
                                    for (cid2, cv2) in children(kv) {
                                        match cid2 {
                                            ID_ENCODINGCOMPALGO => e.algo = uint_value(cv2).unwrap_or(0),
                                            ID_ENCODINGCOMPSETTINGS => e.settings = cv2.to_vec(),
                                            _ => {}
                                        }
                                    }
                                }
                                _ => {}
                            }
                        }
                        d.encodings.push(e);
                    }
                }
                _ => {}
            }
        }
        out.push(d);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mux::mkv::{MkvWriter, Unseekable};
    use std::io::Cursor;
    use std::path::PathBuf;
    use std::process::Command;

    /// The reference ffmpeg: `CAPTARE_REF_FFMPEG`, else `ffmpeg` on the PATH.
    fn ffmpeg() -> Option<PathBuf> {
        if let Some(p) = std::env::var_os("CAPTARE_REF_FFMPEG") {
            return Some(PathBuf::from(p));
        }
        let ok = Command::new("ffmpeg").arg("-version").output().map(|o| o.status.success()).unwrap_or(false);
        if ok {
            Some(PathBuf::from("ffmpeg"))
        } else {
            eprintln!("skipping: no reference ffmpeg (set CAPTARE_REF_FFMPEG or put ffmpeg on the PATH)");
            None
        }
    }

    fn run(ff: &Path, args: &[&str]) -> std::process::Output {
        let o = Command::new(ff).args(["-hide_banner", "-nostdin", "-y"]).args(args).output().expect("running ffmpeg");
        assert!(o.status.success(), "ffmpeg {args:?} failed: {}", String::from_utf8_lossy(&o.stderr));
        o
    }

    fn framemd5(ff: &Path, file: &Path) -> String {
        let o = run(ff, &["-v", "error", "-i", file.to_str().unwrap(), "-map", "0", "-c", "copy", "-f", "framemd5", "-"]);
        String::from_utf8_lossy(&o.stdout).lines().filter(|l| !l.starts_with('#') || l.starts_with("#tb")).collect::<Vec<_>>().join("\n")
    }

    fn null_errors(ff: &Path, file: &Path) -> String {
        let o = run(ff, &["-v", "error", "-i", file.to_str().unwrap(), "-map", "0", "-f", "null", "-"]);
        String::from_utf8_lossy(&o.stderr).into_owned()
    }

    const MASTERS: &[u32] = &[
        EBML_ID_HEADER,
        ID_SEGMENT,
        ID_SEEKHEAD,
        ID_SEEKENTRY,
        ID_INFO,
        ID_TRACKS,
        ID_TRACKENTRY,
        ID_TRACKVIDEO,
        ID_TRACKAUDIO,
        ID_VIDEOCOLOR,
        ID_CLUSTER,
        ID_BLOCKGROUP,
        ID_CUES,
        ID_POINTENTRY,
        ID_CUETRACKPOSITION,
        ID_TAGS,
        ID_TAG,
        ID_TAGTARGETS,
        ID_SIMPLETAG,
        ID_TRACKCONTENTENCODINGS,
        ID_TRACKCONTENTENCODING,
        ID_ENCODINGCOMPRESSION,
    ];

    /// The element tree as text: one line per element, leaves with their value (blocks by
    /// header and a hash of the frame).
    fn tree(data: &[u8]) -> Vec<String> {
        fn walk(d: &[u8], depth: usize, out: &mut Vec<String>) {
            let mut p = 0;
            while p < d.len() {
                let Some((id, il)) = read_id(&d[p..]) else {
                    out.push(format!("{:w$}<damaged at {p}>", "", w = depth * 2));
                    return;
                };
                let Some((size, sl)) = read_length(&d[p + il..]) else {
                    out.push(format!("{:w$}<damaged at {p}>", "", w = depth * 2));
                    return;
                };
                let start = p + il + sl;
                let size = if size == UNKNOWN_SIZE { (d.len() - start) as u64 } else { size };
                let end = (start as u64 + size).min(d.len() as u64) as usize;
                let v = &d[start..end];
                let ind = depth * 2;
                if MASTERS.contains(&id) {
                    out.push(format!("{:ind$}{id:X} [{size}]", ""));
                    walk(v, depth + 1, out);
                } else if id == ID_SIMPLEBLOCK || id == ID_BLOCK {
                    let (n, nl) = read_num(v, 8).unwrap_or((0, 1));
                    let h = &v[nl.min(v.len())..];
                    let ts = if h.len() >= 3 { i16::from_be_bytes([h[0], h[1]]) } else { 0 };
                    let fl = h.get(2).copied().unwrap_or(0);
                    let crc = crc32fast::hash(h.get(3..).unwrap_or(&[]));
                    out.push(format!("{:ind$}{id:X} trk{n} ts{ts} fl{fl:02x} len{} crc{crc:08x}", "", v.len()));
                } else {
                    let val = if v.len() <= 8 && !matches!(id, ID_CODECID | ID_TRACKLANGUAGE | ID_MUXINGAPP | ID_WRITINGAPP | EBML_ID_DOCTYPE | ID_SEEKID | EBML_ID_CRC32 | ID_TAGNAME) {
                        if matches!(id, ID_DURATION | ID_AUDIOSAMPLINGFREQ | ID_AUDIOOUTSAMPLINGFREQ) {
                            format!("{}", float_value(v).unwrap_or(f64::NAN))
                        } else {
                            format!("{}", uint_value(v).unwrap_or(0))
                        }
                    } else {
                        format!("{:02x?}", &v[..v.len().min(48)])
                    };
                    out.push(format!("{:ind$}{id:X} [{size}] {val}", ""));
                }
                p = end;
            }
        }
        let mut out = Vec::new();
        walk(data, 0, &mut out);
        out
    }

    fn diff(a: &[String], b: &[String]) -> Vec<String> {
        let mut d = Vec::new();
        for i in 0..a.len().max(b.len()) {
            let x = a.get(i).map(|s| s.as_str()).unwrap_or("<none>");
            let y = b.get(i).map(|s| s.as_str()).unwrap_or("<none>");
            if x != y {
                d.push(format!("{i}: ours {x} | ffmpeg {y}"));
            }
        }
        d
    }

    /// Our reader into our writer, bit-exact as ffmpeg `-fflags +bitexact -c copy`.
    fn remux_ours(src: &Path, dst: &Path, webm: bool, live: bool) {
        let mut r = MkvReader::open(src).unwrap();
        let mut opts = r.writer_options(webm, "Lavf");
        opts.bitexact = true;
        opts.live = live;
        opts.metadata.retain(|(k, _)| !k.eq_ignore_ascii_case("encoder"));
        let tracks = r.tracks().to_vec();
        let f = std::io::BufWriter::new(File::create(dst).unwrap());
        let mut w = MkvWriter::with_options(f, &tracks, opts).unwrap();
        while let Some((p, e)) = r.read_packet_with().unwrap() {
            w.write_packet_with(&p, e).unwrap();
        }
        w.finish().unwrap();
    }

    /// Encodes a source with ffmpeg, remuxes it with ffmpeg and with us, and compares.
    fn check_round_trip(name: &str, encode: &[&str], ext: &str) {
        let Some(ff) = ffmpeg() else { return };
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join(format!("src.{ext}"));
        let refp = dir.path().join(format!("ref.{ext}"));
        let ours = dir.path().join(format!("ours.{ext}"));
        let mut args: Vec<&str> = encode.to_vec();
        args.push(src.to_str().unwrap());
        run(&ff, &args);
        run(&ff, &["-v", "error", "-i", src.to_str().unwrap(), "-map", "0", "-c", "copy", "-fflags", "+bitexact", refp.to_str().unwrap()]);
        remux_ours(&src, &ours, ext == "webm", false);
        let (a, b) = (std::fs::read(&ours).unwrap(), std::fs::read(&refp).unwrap());
        let d = diff(&tree(&a), &tree(&b));
        assert!(d.is_empty(), "{name}: element trees differ:\n{}", d[..d.len().min(40)].join("\n"));
        assert_eq!(framemd5(&ff, &ours), framemd5(&ff, &refp), "{name}: framemd5");
        assert_eq!(null_errors(&ff, &ours), "", "{name}: ffmpeg errors decoding ours");
        assert_eq!(a, b, "{name}: not byte-identical although the trees match");
        eprintln!("{name}: {} bytes, identical to ffmpeg's remux", a.len());

        // Streaming: the same packets through a non-seekable reader with small random reads.
        let mut file_pkts = Vec::new();
        let mut r = MkvReader::open(&src).unwrap();
        while let Some(p) = r.read_packet_with().unwrap() {
            file_pkts.push(p);
        }
        let data = std::fs::read(&src).unwrap();
        let mut s = MkvReader::from_stream(Chunky::new(data, 7)).unwrap();
        assert_eq!(s.tracks(), r.tracks());
        let mut stream_pkts = Vec::new();
        while let Some(p) = s.read_packet_with().unwrap() {
            stream_pkts.push(p);
        }
        assert_eq!(stream_pkts.len(), file_pkts.len(), "{name}: stream packet count");
        assert!(stream_pkts == file_pkts, "{name}: stream packets differ");
    }

    /// A non-seekable reader returning small random-size chunks.
    struct Chunky {
        data: Vec<u8>,
        pos: usize,
        state: u64,
    }

    impl Chunky {
        fn new(data: Vec<u8>, seed: u64) -> Chunky {
            Chunky { data, pos: 0, state: seed }
        }
    }

    impl Read for Chunky {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            self.state = self.state.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            let n = ((self.state >> 33) % 97 + 1) as usize;
            let n = n.min(buf.len()).min(self.data.len() - self.pos);
            buf[..n].copy_from_slice(&self.data[self.pos..self.pos + n]);
            self.pos += n;
            Ok(n)
        }
    }

    const SRC_AV: &[&str] = &["-v", "error", "-f", "lavfi", "-i", "testsrc=size=320x240:rate=30", "-f", "lavfi", "-i", "sine=f=440:r=48000", "-t", "3"];

    #[test]
    fn mkv_round_trip_h264_aac() {
        let mut a = SRC_AV.to_vec();
        a.extend(["-c:v", "libx264", "-g", "30", "-c:a", "aac", "-f", "matroska"]);
        check_round_trip("h264+aac", &a, "mkv");
    }

    #[test]
    fn mkv_round_trip_h264_long_clusters() {
        // 12 s: clusters split at the 5 s limit, keyframes every 2 s, B-frames.
        let a = [
            "-v", "error", "-f", "lavfi", "-i", "testsrc=size=160x120:rate=25", "-f", "lavfi", "-i", "sine=f=300:r=44100:d=12",
            "-t", "12", "-c:v", "libx264", "-preset", "ultrafast", "-bf", "2", "-g", "50", "-c:a", "aac", "-ac", "2", "-f", "matroska",
        ];
        check_round_trip("h264 long", &a, "mkv");
    }

    #[test]
    fn mkv_round_trip_vp9_opus_webm() {
        let mut a = SRC_AV.to_vec();
        a.extend(["-c:v", "libvpx-vp9", "-deadline", "realtime", "-cpu-used", "8", "-g", "25", "-c:a", "libopus", "-f", "webm"]);
        check_round_trip("vp9+opus", &a, "webm");
    }

    #[test]
    fn mkv_round_trip_hevc() {
        let mut a = SRC_AV.to_vec();
        a.extend(["-c:v", "libx265", "-x265-params", "log-level=none:keyint=30", "-preset", "ultrafast", "-c:a", "libopus", "-f", "matroska"]);
        check_round_trip("hevc+opus", &a, "mkv");
    }

    #[test]
    fn mkv_round_trip_av1() {
        let a = [
            "-v", "error", "-f", "lavfi", "-i", "testsrc=size=128x96:rate=10", "-t", "2", "-c:v", "libaom-av1", "-cpu-used", "8",
            "-g", "10", "-f", "webm",
        ];
        check_round_trip("av1", &a, "webm");
    }

    #[test]
    fn mkv_round_trip_pcm() {
        let a = [
            "-v", "error", "-f", "lavfi", "-i", "sine=f=440:r=44100:d=2", "-f", "lavfi", "-i", "sine=f=220:r=48000:d=2", "-map", "0",
            "-map", "1", "-c:a:0", "pcm_s16le", "-c:a:1", "pcm_f32le", "-f", "matroska",
        ];
        check_round_trip("pcm", &a, "mkv");
    }

    #[test]
    fn mkv_live_output_matches_ffmpeg() {
        let Some(ff) = ffmpeg() else { return };
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("src.mkv");
        let mut a = SRC_AV.to_vec();
        a.extend(["-c:v", "libx264", "-g", "30", "-c:a", "aac", src.to_str().unwrap()]);
        run(&ff, &a);
        let refp = dir.path().join("ref.mkv");
        run(&ff, &["-v", "error", "-i", src.to_str().unwrap(), "-c", "copy", "-fflags", "+bitexact", "-live", "1", refp.to_str().unwrap()]);
        let ours = dir.path().join("ours.mkv");
        remux_ours(&src, &ours, false, true);
        let (a, b) = (std::fs::read(&ours).unwrap(), std::fs::read(&refp).unwrap());
        let d = diff(&tree(&a), &tree(&b));
        assert!(d.is_empty(), "live: element trees differ:\n{}", d[..d.len().min(40)].join("\n"));
        assert_eq!(a, b);

        // Into a pipe: ffmpeg's pipe output against our Unseekable writer.
        let o = run(&ff, &["-v", "error", "-i", src.to_str().unwrap(), "-c", "copy", "-fflags", "+bitexact", "-live", "1", "-f", "matroska", "-"]);
        let mut r = MkvReader::open(&src).unwrap();
        let mut opts = r.writer_options(false, "Lavf");
        opts.bitexact = true;
        opts.metadata.retain(|(k, _)| !k.eq_ignore_ascii_case("encoder"));
        let tracks = r.tracks().to_vec();
        let mut w = MkvWriter::new_streaming(Vec::new(), &tracks, opts).unwrap();
        while let Some((p, e)) = r.read_packet_with().unwrap() {
            w.write_packet_with(&p, e).unwrap();
        }
        let Unseekable(piped) = w.finish().unwrap();
        let d = diff(&tree(&piped), &tree(&o.stdout));
        assert!(d.is_empty(), "pipe: element trees differ:\n{}", d[..d.len().min(40)].join("\n"));

        // And the live file read back from a non-seekable stream (unknown-size Segment).
        let mut s = MkvReader::from_stream(Chunky::new(piped, 3)).unwrap();
        let mut f = MkvReader::open(&src).unwrap();
        let mut n = 0;
        loop {
            let x = s.read_packet().unwrap();
            let y = f.read_packet().unwrap();
            assert_eq!(x, y);
            if x.is_none() {
                break;
            }
            n += 1;
        }
        assert!(n > 100);
    }

    /// GStreamer `matroskamux streamable=true` style: unknown-size Segment and Clusters,
    /// no Cues, no SeekHead.
    fn to_unknown_sizes(data: &[u8]) -> Vec<u8> {
        let mut out = EbmlBuf::new();
        let mut p = 0;
        while p < data.len() {
            let (id, il) = read_id(&data[p..]).unwrap();
            let (size, sl) = read_length(&data[p + il..]).unwrap();
            let start = p + il + sl;
            let size = if size == UNKNOWN_SIZE { (data.len() - start) as u64 } else { size };
            if id == ID_SEGMENT {
                out.put_id(id);
                out.put_size_unknown(8);
                for (cid, v) in children(&data[start..start + size as usize]) {
                    match cid {
                        ID_CLUSTER => {
                            out.put_id(cid);
                            out.put_size_unknown(1);
                            out.put_bytes(v);
                        }
                        ID_CUES | ID_SEEKHEAD | EBML_ID_VOID => {}
                        _ => out.put_binary(cid, v),
                    }
                }
            } else {
                out.put_bytes(&data[p..start + size as usize]);
            }
            p = start + size as usize;
        }
        out.data
    }

    #[test]
    fn mkv_unknown_size_stream() {
        let Some(ff) = ffmpeg() else { return };
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("src.webm");
        let mut a = SRC_AV.to_vec();
        a.extend(["-c:v", "libvpx-vp9", "-deadline", "realtime", "-cpu-used", "8", "-c:a", "libopus", src.to_str().unwrap()]);
        run(&ff, &a);
        let data = std::fs::read(&src).unwrap();
        let live = to_unknown_sizes(&data);
        let mut f = MkvReader::open(&src).unwrap();
        let mut s = MkvReader::from_stream(Chunky::new(live.clone(), 11)).unwrap();
        assert_eq!(s.tracks(), f.tracks());
        let mut n = 0;
        loop {
            let x = s.read_packet_with().unwrap();
            let y = f.read_packet_with().unwrap();
            assert_eq!(x, y);
            if x.is_none() {
                break;
            }
            n += 1;
        }
        assert!(n > 100, "{n} packets");
        // ffmpeg reads the crafted stream too, with the same frames.
        let lp = dir.path().join("live.webm");
        std::fs::write(&lp, &live).unwrap();
        assert_eq!(null_errors(&ff, &lp), "");
        // A seekable reader of the same bytes (unknown sizes, no Cues: seeking scans).
        let mut r = MkvReader::new(Cursor::new(live)).unwrap();
        r.seek(2.0).unwrap();
        let p = r.read_packet().unwrap().unwrap();
        assert!(p.keyframe && p.pts <= 2000 && r.tracks()[p.track].is_video(), "{p:?}");
    }

    #[test]
    fn mkv_seek_with_cues_and_by_scanning() {
        let Some(ff) = ffmpeg() else { return };
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("src.mkv");
        let a = [
            "-v", "error", "-f", "lavfi", "-i", "testsrc=size=160x120:rate=30", "-f", "lavfi", "-i", "sine=r=48000", "-t", "6", "-c:v",
            "libx264", "-preset", "ultrafast", "-g", "30", "-c:a", "aac", src.to_str().unwrap(),
        ];
        run(&ff, &a);
        for live in [false, true] {
            let path = if live {
                // Same file without Cues.
                let p = dir.path().join("nocues.mkv");
                remux_ours(&src, &p, false, true);
                p
            } else {
                src.clone()
            };
            let mut r = MkvReader::open(&path).unwrap();
            for (t, want) in [(2.5, 2000), (0.0, 0), (5.9, 5000), (1.0, 1000), (100.0, 5000)] {
                r.seek(t).unwrap();
                let p = r.read_packet().unwrap().unwrap();
                assert!(r.tracks()[p.track].is_video() && p.keyframe, "live={live} t={t}: {p:?}");
                assert_eq!(p.pts, want, "live={live} t={t}");
                // Nothing older than the keyframe follows.
                for _ in 0..20 {
                    if let Some(q) = r.read_packet().unwrap() {
                        assert!(q.pts >= want - 50, "live={live} t={t}: {q:?}");
                    }
                }
            }
        }
    }

    /// A small Matroska file built by hand: one PCM track, laced blocks, header stripping.
    fn crafted(lacing: u8, strip: Option<&[u8]>) -> (Vec<u8>, Vec<Vec<u8>>) {
        let frames: Vec<Vec<u8>> = vec![vec![1; 300], vec![2; 5], vec![3; 255], vec![4; 300]];
        let mut b = EbmlBuf::new();
        let mut e = EbmlBuf::new();
        e.put_string(EBML_ID_DOCTYPE, "matroska");
        b.put_binary(EBML_ID_HEADER, &e.data);
        let mut seg = EbmlBuf::new();
        let mut info = EbmlBuf::new();
        info.put_uint(ID_TIMECODESCALE, 1_000_000);
        seg.put_binary(ID_INFO, &info.data);
        let mut te = EbmlBuf::new();
        te.put_uint(ID_TRACKNUMBER, 1);
        te.put_uint(ID_TRACKTYPE, 2);
        te.put_string(ID_CODECID, "A_PCM/INT/LIT");
        te.put_uint(ID_TRACKDEFAULTDURATION, 10_000_000);
        let mut au = EbmlBuf::new();
        au.put_float(ID_AUDIOSAMPLINGFREQ, 48000.0);
        au.put_uint(ID_AUDIOCHANNELS, 2);
        au.put_uint(ID_AUDIOBITDEPTH, 16);
        te.put_binary(ID_TRACKAUDIO, &au.data);
        if let Some(h) = strip {
            let mut comp = EbmlBuf::new();
            comp.put_uint(ID_ENCODINGCOMPALGO, 3);
            comp.put_binary(ID_ENCODINGCOMPSETTINGS, h);
            let mut enc = EbmlBuf::new();
            enc.put_binary(ID_ENCODINGCOMPRESSION, &comp.data);
            let mut encs = EbmlBuf::new();
            encs.put_binary(ID_TRACKCONTENTENCODING, &enc.data);
            te.put_binary(ID_TRACKCONTENTENCODINGS, &encs.data);
        }
        let mut tracks = EbmlBuf::new();
        tracks.put_binary(ID_TRACKENTRY, &te.data);
        seg.put_binary(ID_TRACKS, &tracks.data);
        let stored: Vec<Vec<u8>> = frames
            .iter()
            .map(|f| match strip {
                Some(h) => [h, f.as_slice()].concat(),
                None => f.clone(),
            })
            .collect();
        let mut cl = EbmlBuf::new();
        cl.put_uint(ID_CLUSTERTIMECODE, 100);
        let mut blk = EbmlBuf::new();
        blk.put_num(1, 1);
        blk.put_bytes(&0i16.to_be_bytes());
        blk.put_u8(0x80 | (lacing << 1));
        blk.put_u8(frames.len() as u8 - 1);
        match lacing {
            1 => {
                for f in &frames[..frames.len() - 1] {
                    let mut n = f.len();
                    while n >= 255 {
                        blk.put_u8(255);
                        n -= 255;
                    }
                    blk.put_u8(n as u8);
                }
            }
            3 => {
                blk.put_num(frames[0].len() as u64, 2);
                for k in 1..frames.len() - 1 {
                    let delta = frames[k].len() as i64 - frames[k - 1].len() as i64;
                    blk.put_num((delta + 8191) as u64, 2);
                }
            }
            _ => {}
        }
        for f in &frames {
            blk.put_bytes(f);
        }
        cl.put_binary(ID_SIMPLEBLOCK, &blk.data);
        seg.put_binary(ID_CLUSTER, &cl.data);
        b.put_binary(ID_SEGMENT, &seg.data);
        (b.data, stored.into_iter().map(|s| match strip { Some(h) => [h, &s[h.len()..]].concat(), None => s }).collect())
    }

    #[test]
    fn mkv_lacing_and_header_stripping() {
        for lacing in [1u8, 3] {
            let (file, frames) = crafted(lacing, None);
            let mut r = MkvReader::new(Cursor::new(file)).unwrap();
            assert_eq!(r.tracks()[0].codec, Codec::PcmS16le);
            let mut got = Vec::new();
            while let Some(p) = r.read_packet().unwrap() {
                got.push(p);
            }
            assert_eq!(got.len(), 4, "lacing {lacing}");
            for (k, p) in got.iter().enumerate() {
                assert_eq!(p.data, frames[k], "lacing {lacing} frame {k}");
                assert_eq!(p.pts, 100 + 10 * k as i64);
                assert_eq!(p.duration, 10);
            }
        }
        // Fixed-size lacing.
        let mut b = EbmlBuf::new();
        b.put_num(1, 1);
        b.put_bytes(&[0, 0, 0x80 | 4, 2]);
        b.put_bytes(&[7u8; 30]);
        // Parsed directly: a reader of any file gives the block its track.
        let (file, _) = crafted(0, None);
        let mut r = MkvReader::new(Cursor::new(file)).unwrap();
        r.parse_block(&b.data, 0, 0, 0, None, 0, 0).unwrap();
        let ps: Vec<_> = r.queue.drain(..).map(|(p, _)| p).collect();
        assert_eq!(ps.len(), 3);
        assert!(ps.iter().all(|p| p.data == vec![7u8; 10]));

        // Header stripping: the stripped bytes come back.
        let (file, _) = crafted(1, Some(&[0xAA, 0xBB]));
        let mut r = MkvReader::new(Cursor::new(file)).unwrap();
        let p = r.read_packet().unwrap().unwrap();
        assert_eq!(&p.data[..2], &[0xAA, 0xBB]);
        assert_eq!(p.data.len(), 302);
        let p = r.read_packet().unwrap().unwrap();
        assert_eq!(p.data, [&[0xAA, 0xBB][..], &[2u8; 5]].concat());
    }

    fn lcg(state: &mut u64) -> u64 {
        *state = state.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        *state >> 33
    }

    fn read_all<R: Read>(r: Result<MkvReader<R>>) -> (usize, bool) {
        let Ok(mut r) = r else { return (0, true) };
        let mut n = 0;
        loop {
            match r.read_packet() {
                Ok(Some(_)) => n += 1,
                Ok(None) => return (n, false),
                Err(_) => {
                    assert!(matches!(r.read_packet(), Ok(None)), "reads after an error end");
                    return (n, true);
                }
            }
        }
    }

    #[test]
    fn mkv_garbage_and_truncation() {
        let mut st = 1u64;
        for len in [0usize, 1, 4, 13, 100, 5000, 100_000] {
            let data: Vec<u8> = (0..len).map(|_| lcg(&mut st) as u8).collect();
            let (_, _) = read_all(MkvReader::new(Cursor::new(data.clone())));
            let (_, _) = read_all(MkvReader::from_stream(Cursor::new(data)));
        }
        // A real file, cut and damaged.
        let mut w = MkvWriter::new(Cursor::new(Vec::new()), &[pcm_track()], false).unwrap();
        for i in 0..200 {
            w.write_packet(&Packet { track: 0, pts: i * 10, dts: i * 10, duration: 10, keyframe: true, data: vec![i as u8; 1920] }).unwrap();
        }
        let file = w.finish().unwrap().into_inner();
        let (full, err) = read_all(MkvReader::new(Cursor::new(file.clone())));
        assert_eq!((full, err), (200, false));
        for cut in (0..file.len()).step_by(997).chain([file.len() - 1, file.len() - 5]) {
            let (n, _) = read_all(MkvReader::new(Cursor::new(file[..cut].to_vec())));
            assert!(n <= 200);
            let (m, _) = read_all(MkvReader::from_stream(Cursor::new(file[..cut].to_vec())));
            assert!(m <= 200);
        }
        let (n, err) = read_all(MkvReader::from_stream(Cursor::new(file[..file.len() - 3000].to_vec())));
        assert!(n > 150 && n < 200, "{n} {err}");
        for k in 0..300 {
            let mut d = file.clone();
            for _ in 0..1 + k % 8 {
                let at = lcg(&mut st) as usize % d.len();
                d[at] ^= 1 << (lcg(&mut st) % 8);
            }
            let (n, _) = read_all(MkvReader::new(Cursor::new(d.clone())));
            assert!(n <= 400);
            let mut r = MkvReader::new(Cursor::new(d.clone()));
            if let Ok(r) = &mut r {
                let _ = r.seek(0.7);
                let _ = r.read_packet();
            }
            let _ = read_all(MkvReader::from_stream(Cursor::new(d)));
        }
    }

    fn pcm_track() -> Track {
        Track {
            codec: Codec::PcmS16le,
            kind: TrackKind::Audio { sample_rate: 48000, channels: 2 },
            time_base: Rational::new(1, 1000),
            extradata: Vec::new(),
            duration: None,
            codec_tag: String::new(),
        }
    }

    #[test]
    fn mkv_writer_basics() {
        // Track options and tags survive a round trip through our reader.
        let video = Track {
            codec: Codec::Vp9,
            kind: TrackKind::Video { width: 64, height: 48, frame_rate: Some(Rational::new(30000, 1001)) },
            time_base: Rational::new(1, 90000),
            extradata: Vec::new(),
            duration: None,
            codec_tag: String::new(),
        };
        let opts = MkvOptions { tracks: vec![
            MkvTrackOptions {
                language: Some("fra".into()),
                default: true,
                metadata: vec![("comment".into(), "hi".into())],
                video: MkvVideoProps { color_range: Some(1), color_matrix: Some(1), field_order: FieldOrder::Progressive, ..Default::default() },
                ..Default::default()
            },
            MkvTrackOptions::default(),
        ], ..MkvOptions::default() };
        let mut w = MkvWriter::with_options(Cursor::new(Vec::new()), &[video, pcm_track()], opts).unwrap();
        for i in 0..90i64 {
            w.write_packet(&Packet { track: 0, pts: i * 3003, dts: i * 3003, duration: 3003, keyframe: i % 30 == 0, data: vec![1, 2, 3] }).unwrap();
            w.write_packet(&Packet { track: 1, pts: i * 33, dts: i * 33, duration: 33, keyframe: false, data: vec![0; 64] }).unwrap();
        }
        let file = w.finish().unwrap().into_inner();
        let mut r = MkvReader::new(Cursor::new(file)).unwrap();
        assert_eq!(r.tracks()[0].kind, TrackKind::Video { width: 64, height: 48, frame_rate: Some(Rational::new(30000, 1001)) });
        let i = &r.track_info()[0];
        assert_eq!(i.language, "fra");
        assert!(i.default && !r.track_info()[1].default);
        assert_eq!(i.video.color_range, Some(1));
        assert_eq!(i.video.field_order, FieldOrder::Progressive);
        assert!(i.tags.contains(&("COMMENT".into(), "hi".into())));
        assert!(i.tags.iter().any(|(k, v)| k == "DURATION" && v.starts_with("00:00:03.00")));
        assert!((r.duration_secs().unwrap() - 3.003).abs() < 0.002);
        let mut n = 0;
        while let Some(p) = r.read_packet().unwrap() {
            if r.tracks()[p.track].is_audio() {
                assert!(p.keyframe, "audio packets are keyframes");
            }
            n += 1;
        }
        assert_eq!(n, 180);
        // WebM refuses H.264 and PCM.
        assert!(MkvWriter::new(Cursor::new(Vec::new()), &[pcm_track()], true).is_err());
    }
}
