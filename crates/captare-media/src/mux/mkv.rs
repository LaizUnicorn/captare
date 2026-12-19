//! Matroska and WebM writer (what `ffmpeg -f matroska` / `-f webm` wrote).
//!
//! Follows FFmpeg's libavformat/matroskaenc.c (header, SeekHead, Info, Tracks, Tags, Clusters,
//! SimpleBlock / BlockGroup, Cues, the trailer's fix-ups, the live mode), the parts of
//! libavformat/mux.c it relies on (`avoid_negative_ts`, audio packets being keyframes),
//! libavformat/av1.c (`ff_isom_write_av1c`, `ff_av1_filter_obus`), libavcodec/mpeg4audio.c
//! (the AudioSpecificConfig sample rates) and libavcodec/opus/frame_duration_tab.c. Rust port
//! of FFmpeg (LGPL-2.1-or-later), see NOTICE.
//!
//! What the caller gives is what ffmpeg's muxer got in `AVCodecParameters`: the [`Track`]s
//! plus [`MkvTrackOptions`] for what `Track` does not carry (language, default flag, initial
//! padding, colour description, field order...). With those set as ffmpeg had them the element
//! tree is ffmpeg's; the differences left are the app strings, the random UIDs and what the
//! module notes of [`MkvWriter`] list.

use std::fs::File;
use std::hash::{BuildHasher, Hasher};
use std::io::{self, BufWriter, Seek, SeekFrom, Write};
use std::path::Path;

use anyhow::{Context, Result, bail};

use crate::demux::ebml::*;
use crate::types::{Codec, Packet, Rational, Track, TrackKind, rescale_q, rescale_rnd, Round};

const MS: Rational = Rational::new(1, 1000);
const NS: Rational = Rational::new(1, 1_000_000_000);

/// Level 1 elements a SeekHead entry is reserved for (FFmpeg's `MAX_SEEKHEAD_ENTRIES`).
const MAX_SEEKHEAD_ENTRIES: usize = 7;
const MAX_SEEKENTRY_SIZE: u64 = 21;
const MAX_CUETRACKPOS_SIZE: u64 = 40;
const DURATION_STRING_LENGTH: usize = 19;
const DURATION_SIMPLETAG_SIZE: usize = 2 + 1 + (2 + 1 + 8) + (2 + 1 + DURATION_STRING_LENGTH);
const OPUS_SEEK_PREROLL: u64 = 80_000_000;
const AV1_SANE_SEQUENCE_HEADER_MAX_BITS: u32 = 3138;
const MAX_PCE_SIZE: u32 = 320;

/// Interlacing of a video track (FFmpeg's `AVFieldOrder`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FieldOrder {
    /// Nothing written.
    #[default]
    Unknown,
    Progressive,
    /// Top field first, top coded first.
    Tt,
    Bb,
    Tb,
    Bt,
}

/// Video properties ffmpeg took from the encoder or the input's codec parameters.
#[derive(Debug, Clone, PartialEq)]
pub struct MkvVideoProps {
    pub field_order: FieldOrder,
    /// Sample aspect ratio; `None` = unknown (Matroska writes DisplayUnit 4 then). Square
    /// pixels (`1:1`) write nothing.
    pub sample_aspect_ratio: Option<Rational>,
    /// `AVColorSpace` / Matroska MatrixCoefficients (2 = unspecified, not written).
    pub color_matrix: Option<u64>,
    /// `AVColorPrimaries` (2 = unspecified).
    pub color_primaries: Option<u64>,
    /// `AVColorTransferCharacteristic` (2 = unspecified).
    pub color_transfer: Option<u64>,
    /// 1 = limited ("tv"), 2 = full ("pc").
    pub color_range: Option<u64>,
    /// Matroska ChromaSitingHorz / ChromaSitingVert (1 = left/top, 2 = half).
    pub chroma_siting: Option<(u64, u64)>,
    /// Content light level (MaxCLL, MaxFALL).
    pub content_light: Option<(u64, u64)>,
}

impl Default for MkvVideoProps {
    fn default() -> MkvVideoProps {
        MkvVideoProps {
            field_order: FieldOrder::Unknown,
            sample_aspect_ratio: Some(Rational::new(1, 1)),
            color_matrix: None,
            color_primaries: None,
            color_transfer: None,
            color_range: None,
            chroma_siting: None,
            content_light: None,
        }
    }
}

/// Per-track settings beyond [`Track`] (stream metadata and disposition in ffmpeg).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct MkvTrackOptions {
    /// TrackName (ffmpeg's `title` stream tag).
    pub name: Option<String>,
    /// Language, `und` when unset.
    pub language: Option<String>,
    /// FlagDefault. ffmpeg's muxer passes the stream's default disposition through, and the
    /// ffmpeg command line no longer sets it, so its files carry FlagDefault 0: `false` writes
    /// that too.
    pub default: bool,
    pub forced: bool,
    /// Encoder delay in samples (`AVCodecParameters.initial_padding`): written as CodecDelay
    /// and added to the timestamps. `None`: the OpusHead pre-skip for Opus, else 0.
    pub initial_padding: Option<i64>,
    /// Samples per audio frame (`AVCodecParameters.frame_size`) for the DefaultDuration.
    /// `None`: 1024 for AAC, 1152/576 for MP3, nothing else (what a remux by ffmpeg had).
    pub frame_size: Option<u32>,
    /// Audio BitDepth; `None`: the PCM width, 32 for AAC / Opus / Vorbis / MP3 (the float
    /// sample format of their decoders, which ffmpeg reported); `Some(0)`: none.
    pub bit_depth: Option<u32>,
    /// Stream tags written as SimpleTags (`DURATION`, `title`, `language`... are skipped as
    /// ffmpeg does).
    pub metadata: Vec<(String, String)>,
    pub video: MkvVideoProps,
}

/// Options of [`MkvWriter::with_options`].
#[derive(Debug, Clone, PartialEq)]
pub struct MkvOptions {
    /// WebM: DocType `webm`, only VP8 / VP9 / AV1 / Vorbis / Opus, no CRC-32, no SegmentUID.
    pub webm: bool,
    /// ffmpeg's `-live 1`: no Duration, no Cues, the Segment size left unknown, clusters of
    /// at most 1 s / 32 KiB. Forced on by [`MkvWriter::new_streaming`].
    pub live: bool,
    /// CRC-32 elements in the level 1 elements (`-write_crc32`, on for Matroska; WebM never).
    pub write_crc: bool,
    /// Milliseconds per cluster before a new one starts (`-cluster_time_limit`); `None` =
    /// ffmpeg's 5000 (1000 live).
    pub cluster_time_limit: Option<i64>,
    /// Bytes per cluster (`-cluster_size_limit`); `None` = 5 MiB (32 KiB live).
    pub cluster_size_limit: Option<usize>,
    /// MuxingApp and WritingApp.
    pub app: String,
    /// Segment title.
    pub title: Option<String>,
    /// Global tags (ffmpeg's command line added `encoder`).
    pub metadata: Vec<(String, String)>,
    /// One per track, or empty for the defaults.
    pub tracks: Vec<MkvTrackOptions>,
    /// `-fflags +bitexact`: apps "Lavf", TrackUIDs 1, 2..., no SegmentUID.
    pub bitexact: bool,
}

impl Default for MkvOptions {
    fn default() -> MkvOptions {
        MkvOptions {
            webm: false,
            live: false,
            write_crc: true,
            cluster_time_limit: None,
            cluster_size_limit: None,
            app: "Captare".into(),
            title: None,
            metadata: vec![("encoder".into(), "Captare".into())],
            tracks: Vec::new(),
            bitexact: false,
        }
    }
}

/// What a block carries besides the frame (packet side data in ffmpeg).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct BlockExtra {
    /// Samples to drop at the end of this audio packet (the end half of FFmpeg's
    /// `AV_PKT_DATA_SKIP_SAMPLES`), written as DiscardPadding. Negative values (the start
    /// half) are not written, as in ffmpeg.
    pub discard_padding: i64,
}

/// A writer for outputs that cannot seek (pipes): [`MkvWriter::new_streaming`].
pub struct Unseekable<W: Write>(pub W);

impl<W: Write> Write for Unseekable<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}

impl<W: Write> Seek for Unseekable<W> {
    fn seek(&mut self, _: SeekFrom) -> io::Result<u64> {
        Err(io::Error::new(io::ErrorKind::Unsupported, "output is not seekable"))
    }
}

struct TrackState {
    track: Track,
    opts: MkvTrackOptions,
    uid: u64,
    track_num: u64,
    track_num_size: usize,
    sample_rate: u32,
    /// In ms (the stream time base).
    ts_offset: i64,
    last_timestamp: i64,
    duration: i64,
    has_cue: bool,
    default_duration_low: u64,
    default_duration_high: u64,
    /// Offset in the Tags buffer of the reserved DURATION SimpleTag.
    duration_offset: Option<usize>,
    /// Offset in the Tracks buffer of a CodecPrivate reserved for later (AV1 without av1C).
    codecpriv_offset: usize,
    codecpriv_size: u32,
    needs_av1c: bool,
}

struct Cluster {
    buf: EbmlBuf,
    pos: u64,
    pts: i64,
}

struct CuePoint {
    pts: i64,
    track: usize,
    cluster_pos: u64,
    relative_pos: u64,
}

/// mux.c `guess_pkt_duration` in milliseconds: video one frame at the track's rate, audio
/// `av_get_audio_frame_duration2` (Opus by its packet, else the codec's frame size).
fn guess_duration_ms(t: &Track, data: &[u8]) -> i64 {
    match t.kind {
        TrackKind::Video { frame_rate: Some(fr), .. } if fr.num > 0 && fr.den > 0 => rescale_q(1, fr.inv(), MS),
        TrackKind::Audio { sample_rate, .. } if sample_rate > 0 => {
            let (frame, rate) = match t.codec {
                Codec::Opus => (opus_packet_duration(data).unwrap_or(0), 48000),
                Codec::Aac => (crate::audio::asc::frame_size(&t.extradata).unwrap_or(1024) as i64, sample_rate as i64),
                Codec::Mp3 => (1152, sample_rate as i64),
                _ => (0, 1),
            };
            if frame > 0 { rescale_q(frame, Rational::new(1, rate), MS) } else { 0 }
        }
        _ => 0,
    }
}

/// Matroska / WebM muxer.
///
/// `new` → `write_packet` (in decoding order, interleaved) → `finish`. Packets are in their
/// track's time base and are stored in milliseconds, ffmpeg's TimestampScale.
///
/// Not ported (Captare never wrote them): chapters, attachments, subtitles, block additions,
/// stereo modes, projections, cropping, mastering metadata, DateUTC, `-reserve_index_space` /
/// `-cues_to_front`, DASH, VFW / ACM codec ids, Annex B extradata (H.264 / HEVC must come as
/// avcC / hvcC, as the crate's convention says) and language suffixes on tag names.
pub struct MkvWriter<W: Write + Seek> {
    out: W,
    pos: u64,
    opts: MkvOptions,
    seekable: bool,
    tracks: Vec<TrackState>,
    have_video: bool,
    segment_offset: u64,
    seekhead_pos: u64,
    seekhead_entries: Vec<(u32, u64)>,
    info: EbmlBuf,
    info_pos: u64,
    duration_offset: Option<usize>,
    tracks_buf: EbmlBuf,
    tracks_pos: u64,
    tags: Option<EbmlBuf>,
    tags_pos: u64,
    cluster: Option<Cluster>,
    cluster_time_limit: i64,
    cluster_size_limit: usize,
    cues: Vec<CuePoint>,
    cur_audio: Option<(Packet, BlockExtra)>,
    duration: i64,
    /// `avoid_negative_ts`: `None` until the first packet decided it.
    ts_shift: Option<i64>,
    finished: bool,
}

impl MkvWriter<BufWriter<File>> {
    /// Creates `path` and writes the header.
    pub fn create(path: &Path, tracks: &[Track], webm: bool) -> Result<MkvWriter<BufWriter<File>>> {
        let f = File::create(path).with_context(|| format!("creating {}", path.display()))?;
        MkvWriter::new(BufWriter::new(f), tracks, webm)
    }
}

impl<W: Write> MkvWriter<Unseekable<W>> {
    /// A writer for a pipe or socket: ffmpeg's `-live 1` on a non-seekable output.
    pub fn new_streaming(out: W, tracks: &[Track], mut opts: MkvOptions) -> Result<MkvWriter<Unseekable<W>>> {
        opts.live = true;
        MkvWriter::with_options(Unseekable(out), tracks, opts)
    }
}

impl<W: Write + Seek> MkvWriter<W> {
    /// Writes the header with the default options.
    pub fn new(out: W, tracks: &[Track], webm: bool) -> Result<MkvWriter<W>> {
        MkvWriter::with_options(out, tracks, MkvOptions { webm, ..MkvOptions::default() })
    }

    /// Writes the header (FFmpeg's `mkv_init` + `mkv_write_header`).
    pub fn with_options(out: W, tracks: &[Track], mut opts: MkvOptions) -> Result<MkvWriter<W>> {
        if tracks.is_empty() {
            bail!("Matroska: no tracks");
        }
        if !opts.tracks.is_empty() && opts.tracks.len() != tracks.len() {
            bail!("Matroska: {} track options for {} tracks", opts.tracks.len(), tracks.len());
        }
        if opts.webm {
            opts.write_crc = false;
        }
        let seekable = !opts.live;
        let mut rng = Rng::new();
        let segment_uid: [u8; 16] = {
            let a = rng.next().to_be_bytes();
            let b = rng.next().to_be_bytes();
            let mut u = [0u8; 16];
            u[..8].copy_from_slice(&a);
            u[8..].copy_from_slice(&b);
            u
        };

        let mut states = Vec::with_capacity(tracks.len());
        for (i, t) in tracks.iter().enumerate() {
            check_codec(t, opts.webm)?;
            let topts = opts.tracks.get(i).cloned().unwrap_or_default();
            let uid = if opts.bitexact {
                i as u64 + 1
            } else {
                loop {
                    let u = rng.next();
                    if u != 0 && !states.iter().any(|s: &TrackState| s.uid == u) {
                        break u;
                    }
                }
            };
            let track_num = i as u64 + 1;
            let sample_rate = match t.kind {
                TrackKind::Audio { sample_rate, .. } => sample_rate,
                _ => 0,
            };
            if t.time_base.num <= 0 || t.time_base.den <= 0 {
                bail!("Matroska: track {i} has time base {}", t.time_base);
            }
            states.push(TrackState {
                track: t.clone(),
                opts: topts,
                uid,
                track_num,
                track_num_size: num_size(track_num),
                sample_rate,
                ts_offset: 0,
                last_timestamp: 0,
                duration: 0,
                has_cue: false,
                default_duration_low: 0,
                default_duration_high: 0,
                duration_offset: None,
                codecpriv_offset: 0,
                codecpriv_size: 0,
                needs_av1c: false,
            });
        }

        let (time_limit, size_limit) = if seekable { (5000, 5 * 1024 * 1024) } else { (1000, 32 * 1024) };
        let mut w = MkvWriter {
            out,
            pos: 0,
            cluster_time_limit: opts.cluster_time_limit.unwrap_or(time_limit),
            cluster_size_limit: opts.cluster_size_limit.unwrap_or(size_limit),
            opts,
            seekable,
            tracks: states,
            have_video: false,
            segment_offset: 0,
            seekhead_pos: 0,
            seekhead_entries: Vec::new(),
            info: EbmlBuf::new(),
            info_pos: 0,
            duration_offset: None,
            tracks_buf: EbmlBuf::new(),
            tracks_pos: 0,
            tags: None,
            tags_pos: 0,
            cluster: None,
            cues: Vec::new(),
            cur_audio: None,
            duration: 0,
            ts_shift: None,
            finished: false,
        };
        w.write_header(&segment_uid)?;
        Ok(w)
    }

    fn crc_placeholder(&self, b: &mut EbmlBuf) {
        if self.opts.write_crc {
            b.put_void(6);
        }
    }

    /// An element from a buffer that starts with the CRC placeholder (FFmpeg's
    /// `end_ebml_master_crc32`).
    fn master_crc32(&self, out: &mut EbmlBuf, id: u32, buf: &[u8], length_size: usize) {
        out.put_id(id);
        out.put_length(buf.len() as u64, length_size);
        if self.opts.write_crc {
            let body = &buf[6..];
            let crc = crc32fast::hash(body);
            out.put_binary(EBML_ID_CRC32, &crc.to_le_bytes());
            out.put_bytes(body);
        } else {
            out.put_bytes(buf);
        }
    }

    /// The element as first written when it will be rewritten at the end (FFmpeg's
    /// `end_ebml_master_crc32_tentatively`): the CRC placeholder stays a Void for now.
    fn master_tentative(&mut self, out: &mut EbmlBuf, id: u32, buf: &[u8]) -> u64 {
        let pos = self.pos + out.len() as u64;
        self.seekhead_entries.push((id, pos - self.segment_offset));
        if self.seekable {
            out.put_id(id);
            out.put_length(buf.len() as u64, 0);
            out.put_bytes(buf);
        } else {
            self.master_crc32(out, id, buf, 0);
        }
        pos
    }

    fn write_header(&mut self, segment_uid: &[u8; 16]) -> Result<()> {
        let mut h = EbmlBuf::new();
        let webm = self.opts.webm;
        let version = if !webm || self.tracks.iter().any(|t| t.track.codec == Codec::Opus) { 4 } else { 2 };
        // ebml_write_header
        let mut e = EbmlBuf::new();
        e.put_uint(EBML_ID_EBMLVERSION, 1);
        e.put_uint(EBML_ID_EBMLREADVERSION, 1);
        e.put_uint(EBML_ID_EBMLMAXIDLENGTH, 4);
        e.put_uint(EBML_ID_EBMLMAXSIZELENGTH, 8);
        e.put_string(EBML_ID_DOCTYPE, if webm { "webm" } else { "matroska" });
        e.put_uint(EBML_ID_DOCTYPEVERSION, version);
        e.put_uint(EBML_ID_DOCTYPEREADVERSION, 2);
        h.put_binary(EBML_ID_HEADER, &e.data);
        h.put_id(ID_SEGMENT);
        h.put_size_unknown(8);
        self.segment_offset = h.len() as u64;
        // mkv_start_seekhead
        self.seekhead_pos = h.len() as u64;
        let reserved = MAX_SEEKHEAD_ENTRIES * MAX_SEEKENTRY_SIZE as usize + 14;
        h.put_void(reserved);

        // mkv_write_info
        let mut info = EbmlBuf::new();
        self.crc_placeholder(&mut info);
        info.put_uint(ID_TIMECODESCALE, 1_000_000);
        if let Some(t) = &self.opts.title {
            info.put_string(ID_TITLE, t);
        }
        if !self.opts.bitexact {
            info.put_string(ID_MUXINGAPP, &self.opts.app);
            info.put_string(ID_WRITINGAPP, &self.opts.app);
            if !webm {
                info.put_binary(ID_SEGMENTUID, segment_uid);
            }
        } else {
            info.put_string(ID_MUXINGAPP, "Lavf");
            info.put_string(ID_WRITINGAPP, "Lavf");
        }
        if !self.opts.live {
            self.duration_offset = Some(info.len());
            let metadata_duration = self.metadata_duration();
            if metadata_duration > 0 {
                info.put_float(ID_DURATION, rescale(metadata_duration, 1000, 1_000_000) as f64);
            } else if self.seekable {
                info.put_void(11);
            }
        }
        self.info_pos = self.master_tentative(&mut h, ID_INFO, &info.data.clone());
        self.info = info;

        // mkv_write_tracks
        let mut tb = EbmlBuf::new();
        self.crc_placeholder(&mut tb);
        for i in 0..self.tracks.len() {
            self.write_track(i, &mut tb)?;
        }
        self.tracks_pos = self.master_tentative(&mut h, ID_TRACKS, &tb.data.clone());
        self.tracks_buf = tb;

        // mkv_write_tags
        let mut tags: Option<EbmlBuf> = None;
        let global = self.opts.metadata.clone();
        self.write_tag(&global, &mut tags, 0, None);
        for i in 0..self.tracks.len() {
            let md = self.tracks[i].opts.metadata.clone();
            let reserved = if self.seekable { DURATION_SIMPLETAG_SIZE } else { 0 };
            let uid = self.tracks[i].uid;
            self.write_tag(&md, &mut tags, reserved, Some(uid));
            if self.seekable {
                let t = tags.as_ref().map(|t| t.len()).unwrap_or(0);
                self.tracks[i].duration_offset = Some(t - DURATION_SIMPLETAG_SIZE);
            }
        }
        if let Some(t) = tags {
            self.tags_pos = self.master_tentative(&mut h, ID_TAGS, &t.data.clone());
            self.tags = Some(t);
        }

        if !self.seekable {
            // The SeekHead goes into its reserved room right away.
            let sh = self.seekhead_bytes(reserved);
            let at = self.seekhead_pos as usize;
            h.data[at..at + sh.len()].copy_from_slice(&sh);
        }
        self.emit(&h.data)?;
        Ok(())
    }

    /// `get_metadata_duration`: a DURATION tag of the streams, in microseconds.
    fn metadata_duration(&self) -> i64 {
        let mut max = 0;
        for (k, v) in &self.opts.metadata {
            if k.eq_ignore_ascii_case("duration")
                && let Some(us) = parse_duration_us(v)
                && us > 0
            {
                return us;
            }
        }
        for t in &self.tracks {
            for (k, v) in &t.opts.metadata {
                if k.eq_ignore_ascii_case("duration")
                    && let Some(us) = parse_duration_us(v)
                {
                    max = max.max(us);
                }
            }
        }
        max
    }

    /// `mkv_write_tag`: one Tag element (targets, simple tags, reserved room).
    fn write_tag(&self, md: &[(String, String)], tags: &mut Option<EbmlBuf>, reserved: usize, track_uid: Option<u64>) {
        let mut t = EbmlBuf::new();
        let targets = t.start_master(ID_TAGTARGETS, 4 + 1 + 8);
        if let Some(uid) = track_uid {
            t.put_uid(ID_TAGTARGETS_TRACKUID, uid);
        }
        t.end_master(targets);
        let mut written = false;
        for (k, v) in md {
            let skip = ["title", "stereo_mode", "creation_time", "encoding_tool", "duration"]
                .iter()
                .any(|n| k.eq_ignore_ascii_case(n))
                || (track_uid.is_some() && k.eq_ignore_ascii_case("language"));
            if skip {
                continue;
            }
            let name: String =
                k.chars().map(|c| if c == ' ' { '_' } else { c.to_ascii_uppercase() }).collect();
            let mut s = EbmlBuf::new();
            s.put_string(ID_TAGNAME, &name);
            s.put_string(ID_TAGSTRING, v);
            t.put_binary(ID_SIMPLETAG, &s.data);
            written = true;
        }
        if reserved > 0 {
            t.put_void(reserved);
        } else if !written {
            return;
        }
        let out = tags.get_or_insert_with(|| {
            let mut b = EbmlBuf::new();
            self.crc_placeholder(&mut b);
            b
        });
        out.put_binary(ID_TAG, &t.data);
    }

    /// `mkv_write_track`.
    fn write_track(&mut self, i: usize, pb: &mut EbmlBuf) -> Result<()> {
        let webm = self.opts.webm;
        let seekable = self.seekable;
        let st = &mut self.tracks[i];
        let t = st.track.clone();
        let o = st.opts.clone();
        let m = pb.start_master(ID_TRACKENTRY, 0);
        pb.put_uint(ID_TRACKNUMBER, st.track_num);
        pb.put_uid(ID_TRACKUID, st.uid);
        pb.put_uint(ID_TRACKFLAGLACING, 0);
        if let Some(n) = &o.name {
            pb.put_string(ID_TRACKNAME, n);
        }
        let lang = o.language.as_deref().filter(|l| !l.is_empty()).unwrap_or("und");
        pb.put_string(ID_TRACKLANGUAGE, lang);
        if !o.default {
            pb.put_uint(ID_TRACKFLAGDEFAULT, 0);
        }
        if o.forced {
            pb.put_uint(ID_TRACKFLAGFORCED, 1);
        }
        pb.put_string(ID_CODECID, codec_id(t.codec));

        match &t.kind {
            TrackKind::Video { width, height, frame_rate } => {
                self.have_video = true;
                let st = &mut self.tracks[i];
                pb.put_uint(ID_TRACKTYPE, 1);
                if let Some(fr) = frame_rate
                    && fr.num > 0
                    && fr.den > 0
                {
                    write_default_duration(st, pb, fr.inv());
                }
                // mkv_write_track_video
                let mut v = EbmlBuf::new();
                v.put_uint(ID_VIDEOPIXELWIDTH, *width as u64);
                v.put_uint(ID_VIDEOPIXELHEIGHT, *height as u64);
                match o.video.field_order {
                    FieldOrder::Unknown => {}
                    FieldOrder::Progressive => v.put_uint(ID_VIDEOFLAGINTERLACED, 2),
                    fo => {
                        v.put_uint(ID_VIDEOFLAGINTERLACED, 1);
                        if !webm {
                            let val = match fo {
                                FieldOrder::Tt => 1,
                                FieldOrder::Bb => 6,
                                FieldOrder::Tb => 9,
                                _ => 14,
                            };
                            v.put_uint(ID_VIDEOFIELDORDER, val);
                        }
                    }
                }
                let (w, h) = (*width as i64, *height as i64);
                match o.video.sample_aspect_ratio {
                    Some(sar) if sar.num != 0 && sar.den > 0 => {
                        let d_width = rescale(w, sar.num, sar.den);
                        if d_width > i32::MAX as i64 {
                            bail!("Matroska: overflow in display width");
                        }
                        if d_width != w {
                            if webm {
                                v.put_uint(ID_VIDEODISPLAYWIDTH, d_width as u64);
                                v.put_uint(ID_VIDEODISPLAYHEIGHT, h as u64);
                            } else {
                                let (n, d) = av_reduce(w * sar.num, h * sar.den, 1024 * 1024);
                                v.put_uint(ID_VIDEODISPLAYWIDTH, n as u64);
                                v.put_uint(ID_VIDEODISPLAYHEIGHT, d as u64);
                                v.put_uint(ID_VIDEODISPLAYUNIT, 3);
                            }
                        }
                    }
                    _ => {
                        if !webm {
                            v.put_uint(ID_VIDEODISPLAYUNIT, 4);
                        }
                    }
                }
                // mkv_write_video_color
                let p = &o.video;
                let mut c = EbmlBuf::new();
                if let Some(x) = p.color_transfer
                    && x != 2
                    && x < 19
                {
                    c.put_uint(ID_VIDEOCOLORTRANSFERCHARACTERISTICS, x);
                }
                if let Some(x) = p.color_matrix
                    && x != 2
                    && x < 18
                {
                    c.put_uint(ID_VIDEOCOLORMATRIXCOEFF, x);
                }
                if let Some(x) = p.color_primaries
                    && x != 2
                    && x < 23
                {
                    c.put_uint(ID_VIDEOCOLORPRIMARIES, x);
                }
                if let Some(x) = p.color_range
                    && x != 0
                    && x < 3
                {
                    c.put_uint(ID_VIDEOCOLORRANGE, x);
                }
                if let Some((hz, vt)) = p.chroma_siting
                    && (1..=2).contains(&hz)
                    && (1..=2).contains(&vt)
                {
                    c.put_uint(ID_VIDEOCOLORCHROMASITINGHORZ, hz);
                    c.put_uint(ID_VIDEOCOLORCHROMASITINGVERT, vt);
                }
                if let Some((cll, fall)) = p.content_light {
                    c.put_uint(ID_VIDEOCOLORMAXCLL, cll);
                    c.put_uint(ID_VIDEOCOLORMAXFALL, fall);
                }
                if !c.is_empty() {
                    v.put_binary(ID_VIDEOCOLOR, &c.data);
                }
                pb.put_binary(ID_TRACKVIDEO, &v.data);
            }
            TrackKind::Audio { sample_rate, channels } => {
                let st = &mut self.tracks[i];
                let padding = o.initial_padding.unwrap_or(match t.codec {
                    Codec::Opus if t.extradata.len() >= 12 && t.extradata.starts_with(b"OpusHead") => {
                        u16::from_le_bytes([t.extradata[10], t.extradata[11]]) as i64
                    }
                    _ => 0,
                });
                if padding != 0 {
                    if *sample_rate == 0 || padding < 0 {
                        bail!("Matroska: initial padding is invalid");
                    }
                    let delay = rescale_q(padding, Rational::new(1, *sample_rate as i64), NS);
                    pb.put_uint(ID_CODECDELAY, delay as u64);
                    st.ts_offset = rescale_q(padding, Rational::new(1, *sample_rate as i64), MS);
                }
                let mut sr = *sample_rate as f64;
                let mut out_sr = 0f64;
                if t.codec == Codec::Opus {
                    pb.put_uint(ID_SEEKPREROLL, OPUS_SEEK_PREROLL);
                } else if t.codec == Codec::Aac {
                    if t.extradata.is_empty() {
                        if !seekable {
                            bail!("Matroska: AAC without AudioSpecificConfig on a non-seekable output");
                        }
                    } else {
                        let asc = parse_asc(&t.extradata)
                            .context("Error parsing AAC extradata, unable to determine samplerate")?;
                        sr = asc.0 as f64;
                        out_sr = asc.1 as f64;
                    }
                }
                pb.put_uint(ID_TRACKTYPE, 2);
                let frame_size = o.frame_size.map(|f| f as i64).unwrap_or(match t.codec {
                    Codec::Aac => 1024,
                    Codec::Mp3 if *sample_rate > 0 => {
                        if *sample_rate <= 24000 {
                            576
                        } else {
                            1152
                        }
                    }
                    _ => 0,
                });
                if frame_size > 0 && *sample_rate > 0 {
                    write_default_duration(st, pb, Rational::new(frame_size, *sample_rate as i64));
                }
                let mut a = EbmlBuf::new();
                a.put_uint(ID_AUDIOCHANNELS, *channels as u64);
                a.put_float(ID_AUDIOSAMPLINGFREQ, sr);
                if out_sr != 0.0 {
                    a.put_float(ID_AUDIOOUTSAMPLINGFREQ, out_sr);
                }
                let bit_depth = o.bit_depth.unwrap_or(match t.codec {
                    Codec::PcmS16le => 16,
                    Codec::PcmF32le => 32,
                    Codec::Aac | Codec::Opus | Codec::Vorbis | Codec::Mp3 => 32,
                    _ => 0,
                });
                if bit_depth != 0 {
                    a.put_uint(ID_AUDIOBITDEPTH, bit_depth as u64);
                }
                pb.put_binary(ID_TRACKAUDIO, &a.data);
            }
            TrackKind::Other => bail!("Matroska: only audio and video tracks can be written"),
        }

        // mkv_write_blockadditionmapping
        if seekable {
            pb.put_uint(ID_TRACKMAXBLKADDID, 0);
            if t.is_video() {
                pb.put_void(3 + 4 + 4);
            }
        }

        // mkv_assemble_codecprivate + mkv_put_codecprivate
        let st = &mut self.tracks[i];
        st.codecpriv_offset = pb.len();
        let (cp, reserve) = codec_private(&t)?;
        if reserve > 0 && !seekable && cp.is_empty() && t.codec == Codec::Av1 {
            bail!("Matroska: AV1 without av1C on a non-seekable output");
        }
        let max_payload = cp.len() as u32 + reserve;
        put_codecprivate(pb, max_payload, &cp);
        st.codecpriv_size = max_payload;
        st.needs_av1c = t.codec == Codec::Av1 && cp.is_empty() && reserve > 0;
        pb.end_master(m);
        Ok(())
    }

    fn emit(&mut self, b: &[u8]) -> Result<()> {
        self.out.write_all(b)?;
        self.pos += b.len() as u64;
        Ok(())
    }

    /// Writes one packet (FFmpeg's `mkv_write_packet`).
    pub fn write_packet(&mut self, pkt: &Packet) -> Result<()> {
        self.write_packet_with(pkt, BlockExtra::default())
    }

    /// [`MkvWriter::write_packet`] with the side data of [`BlockExtra`].
    pub fn write_packet_with(&mut self, pkt: &Packet, extra: BlockExtra) -> Result<()> {
        if self.finished {
            bail!("Matroska: packet after finish");
        }
        let Some(st) = self.tracks.get(pkt.track) else {
            bail!("Matroska: packet for track {} of {}", pkt.track, self.tracks.len());
        };
        let tb = st.track.time_base;
        let is_audio = st.track.is_audio();
        let is_video = st.track.is_video();
        let mut p = Packet {
            track: pkt.track,
            pts: rescale_q(pkt.pts, tb, MS),
            dts: rescale_q(pkt.dts, tb, MS),
            duration: rescale_q(pkt.duration.max(0), tb, MS),
            // mux.c: intra-only codecs (all the audio ones here) have keyframes only.
            keyframe: pkt.keyframe || is_audio,
            data: Vec::new(),
        };
        if p.duration == 0 {
            // mux.c guess_pkt_duration, in the stream's time base (ms): a packet whose
            // duration rounds to nothing (an encoder's last few samples) lasts one frame
            p.duration = guess_duration_ms(&st.track, &pkt.data);
        }

        let ts_offset = st.ts_offset;
        // mux.c handle_avoid_negative_ts, with avoid_negative_ts_use_pts as Matroska sets it.
        if self.ts_shift.is_none() {
            let ts = p.pts + ts_offset;
            let shift = if ts < 0 { rescale_rnd(-ts, 1, 1, Round::Up) } else { 0 };
            self.ts_shift = Some(shift);
        }
        let shift = self.ts_shift.unwrap_or(0);
        p.pts += shift;
        p.dts += shift;

        // An AV1 track written without av1C takes it from the first sequence header
        // (FFmpeg's mkv_check_new_extra_data with the extradata a bitstream filter adds).
        if self.tracks[pkt.track].needs_av1c && pkt.keyframe {
            self.fill_av1c(pkt.track, &pkt.data)?;
        }

        let new_cluster = self.cluster.as_ref().is_some_and(|cl| {
            let cluster_time = p.pts - cl.pts + ts_offset;
            let cluster_size = cl.buf.len();
            cluster_size > self.cluster_size_limit
                || cluster_time > self.cluster_time_limit
                || (is_video && p.keyframe && cluster_size > 4 * 1024)
        });
        if new_cluster {
            self.end_cluster()?;
        }

        if let Some((cached, cextra)) = self.cur_audio.take() {
            self.write_packet_internal(&cached, cextra)?;
        }

        p.data = pkt.data.clone();
        if is_audio {
            if !p.data.is_empty() {
                self.cur_audio = Some((p, extra));
            }
        } else {
            self.write_packet_internal(&p, extra)?;
        }
        Ok(())
    }

    fn fill_av1c(&mut self, i: usize, data: &[u8]) -> Result<()> {
        self.tracks[i].needs_av1c = false;
        let Ok(av1c) = write_av1c(data) else {
            return Ok(());
        };
        let st = &self.tracks[i];
        let mut cp = av1c;
        if cp.len() as u32 > st.codecpriv_size {
            cp.truncate(4);
        }
        let mut b = EbmlBuf::new();
        put_codecprivate(&mut b, st.codecpriv_size, &cp);
        let at = st.codecpriv_offset;
        self.tracks_buf.data[at..at + b.len()].copy_from_slice(&b.data);
        Ok(())
    }

    fn end_cluster(&mut self) -> Result<()> {
        if !self.have_video {
            for t in &mut self.tracks {
                t.has_cue = false;
            }
        }
        if let Some(cl) = self.cluster.take() {
            let mut out = EbmlBuf::new();
            self.master_crc32(&mut out, ID_CLUSTER, &cl.buf.data, 0);
            self.emit(&out.data)?;
        }
        Ok(())
    }

    /// `mkv_write_packet_internal`: `p` is in ms, shifted.
    fn write_packet_internal(&mut self, p: &Packet, extra: BlockExtra) -> Result<()> {
        let st = &self.tracks[p.track];
        let keyframe = p.keyframe;
        let duration = p.duration.max(0);
        let ts = p.pts + st.ts_offset;
        let is_video = st.track.is_video();

        if let Some(cl_pts) = self.cluster.as_ref().map(|cl| cl.pts) {
            let cluster_time = ts - cl_pts;
            if cluster_time as i16 as i64 != cluster_time {
                log::warn!(
                    "Matroska: starting a new cluster at a timestamp jump in track {} ({} ms, cluster at {} ms)",
                    p.track,
                    ts,
                    cl_pts
                );
                self.end_cluster()?;
            }
        }
        if self.cluster.is_none() {
            let mut buf = EbmlBuf::new();
            self.crc_placeholder(&mut buf);
            buf.put_uint(ID_CLUSTERTIMECODE, ts.max(0) as u64);
            self.cluster = Some(Cluster { buf, pos: self.pos, pts: ts.max(0) });
        }
        let cl = self.cluster.as_mut().expect("cluster");
        let relative_pos = cl.buf.len() as u64;
        let st = &self.tracks[p.track];
        write_block(&mut cl.buf, st, &p.data, keyframe, ts, cl.pts, duration as u64, extra)?;
        let cluster_pos = cl.pos;

        let st = &mut self.tracks[p.track];
        if keyframe && self.seekable && (is_video || (!self.have_video && !st.has_cue)) && ts >= 0 {
            let cue = CuePoint { pts: ts, track: p.track, cluster_pos: cluster_pos - self.segment_offset, relative_pos };
            let mut idx = self.cues.len();
            while idx > 0 && self.cues[idx - 1].pts > ts {
                idx -= 1;
            }
            self.cues.insert(idx, cue);
            st.has_cue = true;
        }
        st.last_timestamp = ts;
        st.duration = st.duration.max(ts + duration);
        self.duration = self.duration.max(ts + duration);
        Ok(())
    }

    /// The SeekHead element plus the Void filling its reserved room (`mkv_write_seekhead`).
    fn seekhead_bytes(&self, reserved: usize) -> Vec<u8> {
        let mut b = EbmlBuf::new();
        self.crc_placeholder(&mut b);
        for &(id, pos) in &self.seekhead_entries {
            let m = b.start_master(ID_SEEKENTRY, MAX_SEEKENTRY_SIZE);
            b.put_id(ID_SEEKID);
            b.put_length(id_size(id) as u64, 0);
            b.put_id(id);
            b.put_uint(ID_SEEKPOSITION, pos);
            b.end_master(m);
        }
        let mut out = EbmlBuf::new();
        self.master_crc32(&mut out, ID_SEEKHEAD, &b.data, 0);
        let remaining = reserved - out.len();
        out.put_void(remaining);
        out.data
    }

    /// Writes what is buffered, the Cues and the fix-ups (FFmpeg's `mkv_write_trailer`) and
    /// returns the output.
    pub fn finish(mut self) -> Result<W> {
        self.finish_inner()?;
        self.out.flush()?;
        Ok(self.out)
    }

    fn finish_inner(&mut self) -> Result<()> {
        if self.finished {
            return Ok(());
        }
        self.finished = true;
        if let Some((cached, extra)) = self.cur_audio.take() {
            self.write_packet_internal(&cached, extra)?;
        }
        if self.cluster.is_some() {
            self.end_cluster()?;
        }
        if !self.seekable {
            return Ok(());
        }
        let mut endpos = self.pos;

        if !self.cues.is_empty() {
            let mut cues = EbmlBuf::new();
            self.crc_placeholder(&mut cues);
            let mut i = 0;
            while i < self.cues.len() {
                let pts = self.cues[i].pts;
                let mut cp = EbmlBuf::new();
                cp.put_uint(ID_CUETIME, pts as u64);
                let mut has_cue = vec![false; self.tracks.len()];
                while i < self.cues.len() && self.cues[i].pts == pts {
                    let e = &self.cues[i];
                    i += 1;
                    if has_cue[e.track] {
                        continue;
                    }
                    has_cue[e.track] = true;
                    let m = cp.start_master(ID_CUETRACKPOSITION, MAX_CUETRACKPOS_SIZE);
                    cp.put_uint(ID_CUETRACK, self.tracks[e.track].track_num);
                    cp.put_uint(ID_CUECLUSTERPOSITION, e.cluster_pos);
                    cp.put_uint(ID_CUERELATIVEPOSITION, e.relative_pos);
                    cp.end_master(m);
                }
                cues.put_binary(ID_POINTENTRY, &cp.data);
            }
            self.seekhead_entries.push((ID_CUES, self.pos - self.segment_offset));
            let mut out = EbmlBuf::new();
            self.master_crc32(&mut out, ID_CUES, &cues.data, 0);
            self.emit(&out.data)?;
            endpos = self.pos;
        }

        // Segment size.
        let seg_size = endpos - self.segment_offset;
        if seg_size < (1u64 << 56) - 1 {
            let mut b = EbmlBuf::new();
            b.put_length(seg_size, 8);
            self.out.seek(SeekFrom::Start(self.segment_offset - 8))?;
            self.out.write_all(&b.data)?;
        }

        let reserved = MAX_SEEKHEAD_ENTRIES * MAX_SEEKENTRY_SIZE as usize + 14;
        let sh = self.seekhead_bytes(reserved);
        self.out.seek(SeekFrom::Start(self.seekhead_pos))?;
        self.out.write_all(&sh)?;

        // Info with the duration.
        if let Some(off) = self.duration_offset {
            let mut d = EbmlBuf::new();
            d.put_float(ID_DURATION, self.duration as f64);
            self.info.data[off..off + d.len()].copy_from_slice(&d.data);
        }
        let mut out = EbmlBuf::new();
        self.master_crc32(&mut out, ID_INFO, &self.info.data, 0);
        self.out.seek(SeekFrom::Start(self.info_pos))?;
        self.out.write_all(&out.data)?;

        let mut out = EbmlBuf::new();
        self.master_crc32(&mut out, ID_TRACKS, &self.tracks_buf.data, 0);
        self.out.seek(SeekFrom::Start(self.tracks_pos))?;
        self.out.write_all(&out.data)?;

        if let Some(mut tags) = self.tags.take() {
            for st in &self.tracks {
                let Some(off) = st.duration_offset else { continue };
                let secs = st.duration as f64 / 1000.0;
                let mut s = EbmlBuf::new();
                let m = s.start_master(ID_SIMPLETAG, 2 + 1 + 8 + 23);
                s.put_string(ID_TAGNAME, "DURATION");
                let mut text = format_duration(secs).into_bytes();
                text.resize(DURATION_STRING_LENGTH, 0);
                s.put_binary(ID_TAGSTRING, &text);
                s.end_master(m);
                tags.data[off..off + s.len()].copy_from_slice(&s.data);
            }
            let mut out = EbmlBuf::new();
            self.master_crc32(&mut out, ID_TAGS, &tags.data, 0);
            self.out.seek(SeekFrom::Start(self.tags_pos))?;
            self.out.write_all(&out.data)?;
            self.tags = Some(tags);
        }
        self.out.seek(SeekFrom::Start(endpos))?;
        Ok(())
    }
}

/// `"%02d:%02d:%012.9f"` of the DURATION tag.
fn format_duration(secs: f64) -> String {
    let whole = secs as i64;
    format!("{:02}:{:02}:{:012.9}", whole / 3600, (whole / 60) % 60, secs % 60.0)
}

/// `av_parse_time(.., duration = 1)` for the `[-][HH:]MM:SS[.m...]` / `S[.m...]` forms.
fn parse_duration_us(s: &str) -> Option<i64> {
    let s = s.trim_end_matches('\0').trim();
    let (neg, s) = match s.strip_prefix('-') {
        Some(r) => (true, r),
        None => (false, s),
    };
    let (int_part, frac) = match s.find('.') {
        Some(i) => (&s[..i], &s[i + 1..]),
        None => (s, ""),
    };
    let parts: Vec<&str> = int_part.split(':').collect();
    if parts.is_empty() || parts.len() > 3 || parts.iter().any(|p| p.is_empty() || !p.bytes().all(|b| b.is_ascii_digit())) {
        return None;
    }
    let mut secs: i64 = 0;
    for p in &parts {
        secs = secs.checked_mul(60)?.checked_add(p.parse::<i64>().ok()?)?;
    }
    let mut us = secs.checked_mul(1_000_000)?;
    let mut mul = 100_000;
    for b in frac.bytes() {
        if !b.is_ascii_digit() {
            return None;
        }
        us += (b - b'0') as i64 * mul;
        mul /= 10;
    }
    Some(if neg { -us } else { us })
}

fn rescale(a: i64, b: i64, c: i64) -> i64 {
    crate::types::rescale(a, b, c)
}

/// `mkv_write_default_duration`.
fn write_default_duration(st: &mut TrackState, pb: &mut EbmlBuf, d: Rational) {
    pb.put_uint(ID_TRACKDEFAULTDURATION, (1_000_000_000i64 * d.num / d.den) as u64);
    st.default_duration_low = (1000 * d.num / d.den) as u64;
    st.default_duration_high = st.default_duration_low + ((1000 * d.num) % d.den != 0) as u64;
}

fn codec_id(c: Codec) -> &'static str {
    match c {
        Codec::H264 => "V_MPEG4/ISO/AVC",
        Codec::Hevc => "V_MPEGH/ISO/HEVC",
        Codec::Vp8 => "V_VP8",
        Codec::Vp9 => "V_VP9",
        Codec::Av1 => "V_AV1",
        Codec::Aac => "A_AAC",
        Codec::Opus => "A_OPUS",
        Codec::Mp3 => "A_MPEG/L3",
        Codec::Vorbis => "A_VORBIS",
        Codec::Flac => "A_FLAC",
        Codec::PcmS16le => "A_PCM/INT/LIT",
        Codec::PcmF32le => "A_PCM/FLOAT/IEEE",
        Codec::Other => "",
    }
}

fn check_codec(t: &Track, webm: bool) -> Result<()> {
    match t.codec {
        Codec::Other | Codec::Flac => bail!("Matroska: writing {} is not supported", t.codec.name()),
        _ => {}
    }
    if webm && !matches!(t.codec, Codec::Vp8 | Codec::Vp9 | Codec::Av1 | Codec::Vorbis | Codec::Opus) {
        bail!("Only VP8 or VP9 or AV1 video and Vorbis or Opus audio are supported for WebM (got {})", t.codec.name());
    }
    if t.codec.is_video() != t.is_video() {
        bail!("Matroska: {} on a {} track", t.codec.name(), if t.is_video() { "video" } else { "non-video" });
    }
    match t.codec {
        Codec::H264 | Codec::Hevc if t.extradata.len() >= 3 && (t.extradata[..3] == [0, 0, 1] || t.extradata.starts_with(&[0, 0, 0, 1])) => {
            bail!("Matroska: {} extradata must be avcC / hvcC, not Annex B", t.codec.name())
        }
        _ => {}
    }
    Ok(())
}

/// `mkv_assemble_native_codecprivate`: the CodecPrivate and the room to reserve besides.
fn codec_private(t: &Track) -> Result<(Vec<u8>, u32)> {
    let e = &t.extradata;
    Ok(match t.codec {
        Codec::Av1 => {
            if e.is_empty() {
                (Vec::new(), AV1_SANE_SEQUENCE_HEADER_MAX_BITS.div_ceil(8) + 100)
            } else {
                (write_av1c(e).context("Matroska: invalid AV1 extradata")?, 0)
            }
        }
        Codec::H264 => {
            if e.len() <= 6 {
                bail!("Matroska: invalid H.264 extradata");
            }
            (e.clone(), 0)
        }
        Codec::Hevc => {
            if e.len() < 23 || e[0] != 1 {
                bail!("Matroska: invalid hvcC");
            }
            (e.clone(), 0)
        }
        Codec::Aac => {
            if e.is_empty() {
                (Vec::new(), MAX_PCE_SIZE)
            } else {
                (e.clone(), 0)
            }
        }
        _ => (e.clone(), 0),
    })
}

/// `mkv_put_codecprivate`.
fn put_codecprivate(pb: &mut EbmlBuf, max_payload: u32, cp: &[u8]) {
    if max_payload == 0 {
        return;
    }
    let total = 2 + length_size(max_payload as u64) + max_payload as usize;
    let mut total_cp = 0;
    if !cp.is_empty() {
        let mut ls = length_size(cp.len() as u64);
        total_cp = 2 + ls + cp.len();
        if total_cp + 1 == total {
            ls += 1;
            total_cp += 1;
        }
        pb.put_id(ID_CODECPRIVATE);
        pb.put_length(cp.len() as u64, ls);
        pb.put_bytes(cp);
    }
    if total_cp < total {
        pb.put_void(total - total_cp);
    }
}

/// `mkv_write_block`: a SimpleBlock, or a BlockGroup when a BlockDuration or DiscardPadding is
/// needed.
#[allow(clippy::too_many_arguments)]
fn write_block(
    pb: &mut EbmlBuf,
    st: &TrackState,
    data: &[u8],
    keyframe: bool,
    ts: i64,
    cluster_pts: i64,
    duration: u64,
    extra: BlockExtra,
) -> Result<()> {
    let t = &st.track;
    let payload: Vec<u8>;
    let data = if t.codec == Codec::Av1 {
        payload = av1_filter_obus(data).context("Matroska: invalid AV1 packet")?;
        &payload[..]
    } else {
        data
    };
    let mut block_duration = None;
    if duration > 0
        && st.default_duration_high > 0
        && duration != st.default_duration_high
        && duration != st.default_duration_low
    {
        block_duration = Some(duration);
    } else if t.codec == Codec::Opus
        && let Some(samples) = opus_packet_duration(data)
    {
        let parsed = rescale_q(samples, Rational::new(1, 48000), MS) as u64;
        if parsed != duration {
            block_duration = Some(duration);
        }
    }
    let mut discard = None;
    if extra.discard_padding > 0 && st.sample_rate > 0 {
        discard = Some(rescale_q(extra.discard_padding, Rational::new(1, st.sample_rate as i64), NS));
    }
    let rel_ts = (ts - cluster_pts) as i16;
    let mut block = EbmlBuf::new();
    block.put_num(st.track_num, st.track_num_size);
    block.put_bytes(&rel_ts.to_be_bytes());
    let simple = block_duration.is_none() && discard.is_none();
    block.put_u8(if simple && keyframe { 0x80 } else { 0 });
    block.put_bytes(data);
    if simple {
        pb.put_binary(ID_SIMPLEBLOCK, &block.data);
    } else {
        let mut g = EbmlBuf::new();
        g.put_binary(ID_BLOCK, &block.data);
        if let Some(d) = block_duration {
            g.put_uint(ID_BLOCKDURATION, d);
        }
        if let Some(d) = discard {
            g.put_sint(ID_DISCARDPADDING, d);
        }
        if !keyframe {
            g.put_sint(ID_BLOCKREFERENCE, st.last_timestamp - ts);
        }
        pb.put_binary(ID_BLOCKGROUP, &g.data);
    }
    Ok(())
}

/// Samples in an Opus packet (FFmpeg's `parse_opus_packet_duration`).
pub(crate) fn opus_packet_duration(buf: &[u8]) -> Option<i64> {
    const FRAME_DURATION: [u16; 32] = [
        480, 960, 1920, 2880, 480, 960, 1920, 2880, 480, 960, 1920, 2880, 480, 960, 480, 960, 120, 240, 480, 960, 120,
        240, 480, 960, 120, 240, 480, 960, 120, 240, 480, 960,
    ];
    let first = *buf.first()?;
    let config = (first >> 3) as usize;
    let frames = match first & 3 {
        0 => 1,
        1 | 2 => 2,
        _ => (*buf.get(1)? & 0x3F) as i64,
    };
    Some(frames * FRAME_DURATION[config] as i64)
}

/// The core and SBR sample rates of an AudioSpecificConfig (`get_aac_sample_rates` through
/// `avpriv_mpeg4audio_get_config2(.., sync_extension = 1)`).
fn parse_asc(asc: &[u8]) -> Option<(u32, u32)> {
    const RATES: [u32; 16] = [96000, 88200, 64000, 48000, 44100, 32000, 24000, 22050, 16000, 12000, 11025, 8000, 7350, 0, 0, 0];
    let mut gb = BitReader::new(asc);
    let object_type = |gb: &mut BitReader| -> Option<u32> {
        let t = gb.bits(5)?;
        Some(if t == 31 { 32 + gb.bits(6)? } else { t })
    };
    let sample_rate = |gb: &mut BitReader| -> Option<u32> {
        let i = gb.bits(4)?;
        if i == 15 { gb.bits(24) } else { Some(RATES[i as usize]) }
    };
    let mut ot = object_type(&mut gb)?;
    let sr = sample_rate(&mut gb)?;
    let chan_config = gb.bits(4)?;
    if chan_config >= 15 {
        return None;
    }
    let mut ext_sr = 0;
    let mut explicit_sbr = false;
    // AOT_SBR = 5, AOT_PS = 29 (with the MP3onMP4 check).
    if ot == 5 || (ot == 29 && !(gb.peek(3).unwrap_or(0) & 3 != 0 && gb.peek(9).unwrap_or(0) & 0x3F == 0)) {
        explicit_sbr = true;
        ext_sr = sample_rate(&mut gb)?;
        ot = object_type(&mut gb)?;
        if ot == 22 {
            gb.bits(4)?;
        }
    }
    match ot {
        1 | 2 | 3 | 4 | 17 | 23 | 39 => {
            gb.bits(1)?;
        }
        _ => {}
    }
    if !explicit_sbr {
        while gb.left() > 15 {
            if gb.peek(11) == Some(0x2b7) {
                gb.bits(11)?;
                let ext_ot = object_type(&mut gb)?;
                if ext_ot == 5 && gb.bits(1)? == 1 {
                    ext_sr = sample_rate(&mut gb)?;
                    let _ = ext_sr == sr;
                }
                break;
            }
            gb.bits(1)?;
        }
    }
    Some((sr, ext_sr))
}

/// MSB-first bit reader.
pub(crate) struct BitReader<'a> {
    data: &'a [u8],
    pos: usize,
    len: usize,
}

impl<'a> BitReader<'a> {
    pub(crate) fn new(data: &'a [u8]) -> BitReader<'a> {
        BitReader { data, pos: 0, len: data.len() * 8 }
    }

    pub(crate) fn with_bits(data: &'a [u8], bits: usize) -> BitReader<'a> {
        BitReader { data, pos: 0, len: bits.min(data.len() * 8) }
    }

    pub(crate) fn left(&self) -> isize {
        self.len as isize - self.pos as isize
    }

    pub(crate) fn peek(&self, n: u32) -> Option<u32> {
        let mut c = BitReader { data: self.data, pos: self.pos, len: self.len };
        c.bits(n)
    }

    pub(crate) fn bits(&mut self, n: u32) -> Option<u32> {
        let mut v = 0u32;
        for _ in 0..n {
            if self.pos >= self.len {
                return None;
            }
            let b = (self.data[self.pos / 8] >> (7 - self.pos % 8)) & 1;
            v = (v << 1) | b as u32;
            self.pos += 1;
        }
        Some(v)
    }

    pub(crate) fn skip(&mut self, n: usize) -> Option<()> {
        if self.pos + n > self.len {
            return None;
        }
        self.pos += n;
        Some(())
    }
}

/// One OBU: `(total length, payload start, type)` (libavcodec/av1_parse.h `parse_obu_header`).
fn parse_obu_header(buf: &[u8]) -> Option<(usize, usize, u8)> {
    let first = *buf.first()?;
    if first & 0x80 != 0 {
        return None;
    }
    let ty = (first >> 3) & 0xF;
    let ext = first & 4 != 0;
    let has_size = first & 2 != 0;
    let mut p = 1 + ext as usize;
    if p > buf.len() {
        return None;
    }
    let obu_size = if has_size {
        let mut v: u64 = 0;
        let mut i = 0;
        loop {
            let b = *buf.get(p)?;
            p += 1;
            if i < 8 {
                v |= ((b & 0x7F) as u64) << (i * 7);
            }
            i += 1;
            if b & 0x80 == 0 || i >= 8 {
                break;
            }
        }
        v
    } else {
        (buf.len() - 1 - ext as usize) as u64
    };
    let total = (p as u64).checked_add(obu_size)?;
    if total > buf.len() as u64 {
        return None;
    }
    Some((total as usize, p, ty))
}

/// `ff_av1_filter_obus`: drops temporal delimiters, redundant frame headers, tile lists and
/// padding.
pub(crate) fn av1_filter_obus(buf: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(buf.len());
    let mut p = 0;
    while p < buf.len() {
        let (len, _, ty) = parse_obu_header(&buf[p..])?;
        if !matches!(ty, 2 | 7 | 8 | 15) {
            out.extend_from_slice(&buf[p..p + len]);
        }
        p += len;
    }
    Some(out)
}

/// `ff_isom_write_av1c`: an av1C record from one (passed through as it is) or from OBUs with
/// a sequence header.
pub(crate) fn write_av1c(buf: &[u8]) -> Result<Vec<u8>> {
    if buf.is_empty() {
        bail!("empty");
    }
    if buf[0] & 0x80 != 0 {
        if buf[0] & 0x7f != 1 || buf.len() < 4 {
            bail!("bad av1C");
        }
        return Ok(buf.to_vec());
    }
    let mut seq: Option<(&[u8], Av1Seq)> = None;
    let mut meta = Vec::new();
    let mut p = 0;
    while p < buf.len() {
        let Some((len, start, ty)) = parse_obu_header(&buf[p..]) else { bail!("bad OBU") };
        let obu = &buf[p..p + len];
        match ty {
            1 => {
                if len == start || seq.is_some() {
                    bail!("bad sequence header");
                }
                let s = parse_av1_sequence_header(&obu[start..]).ok_or_else(|| anyhow::anyhow!("bad sequence header"))?;
                seq = Some((obu, s));
            }
            5 => {
                if len == start {
                    bail!("bad metadata OBU");
                }
                meta.extend_from_slice(obu);
            }
            _ => {}
        }
        p += len;
    }
    let Some((seq_obu, s)) = seq else { bail!("no sequence header") };
    let mut out = vec![
        0x81,
        ((s.profile as u8) << 5) | (s.level as u8 & 0x1F),
        ((s.tier as u8) << 7)
            | (((s.bitdepth > 8) as u8) << 6)
            | (((s.bitdepth == 12) as u8) << 5)
            | ((s.monochrome as u8) << 4)
            | ((s.ss_x as u8) << 3)
            | ((s.ss_y as u8) << 2)
            | (s.chroma_pos as u8 & 3),
        0,
    ];
    out.extend_from_slice(seq_obu);
    out.extend_from_slice(&meta);
    Ok(out)
}

#[derive(Default)]
struct Av1Seq {
    profile: u32,
    level: u32,
    tier: u32,
    bitdepth: u32,
    monochrome: u32,
    ss_x: u32,
    ss_y: u32,
    chroma_pos: u32,
    /// colour_primaries, transfer_characteristics, matrix_coefficients, color_range.
    color: [u32; 4],
}

/// libavformat/av1.c `parse_sequence_header` (+ `parse_color_config`).
fn parse_av1_sequence_header(buf: &[u8]) -> Option<Av1Seq> {
    // get_obu_bit_length: drop the trailing bits.
    let mut size = buf.len();
    while size > 0 && buf[size - 1] == 0 {
        size -= 1;
    }
    if size == 0 {
        return None;
    }
    let last = buf[size - 1];
    let bits = size * 8 - last.trailing_zeros() as usize - 1;
    let mut gb = BitReader::with_bits(buf, bits);
    let mut s = Av1Seq { profile: gb.bits(3)?, ..Default::default() };
    gb.bits(1)?; // still_picture
    let reduced = gb.bits(1)? != 0;
    if reduced {
        s.level = gb.bits(5)?;
    } else {
        let mut decoder_model_info_present = false;
        let mut buffer_delay_length_minus_1 = 0;
        if gb.bits(1)? != 0 {
            gb.skip(64)?;
            if gb.bits(1)? != 0 {
                // uvlc
                let mut lz = 0;
                while lz < 32 {
                    if gb.left() < 1 || gb.bits(1)? != 0 {
                        break;
                    }
                    lz += 1;
                }
                if lz < 32 {
                    gb.skip(lz)?;
                }
            }
            decoder_model_info_present = gb.bits(1)? != 0;
            if decoder_model_info_present {
                buffer_delay_length_minus_1 = gb.bits(5)? as usize;
                gb.skip(32)?;
                gb.skip(10)?;
            }
        }
        let initial_display_delay_present = gb.bits(1)? != 0;
        let cnt = gb.bits(5)?;
        for i in 0..=cnt {
            gb.skip(12)?;
            let lvl = gb.bits(5)?;
            let tier = if lvl > 7 { gb.bits(1)? } else { 0 };
            if decoder_model_info_present && gb.bits(1)? != 0 {
                gb.skip(buffer_delay_length_minus_1 + 1)?;
                gb.skip(buffer_delay_length_minus_1 + 1)?;
                gb.skip(1)?;
            }
            if initial_display_delay_present && gb.bits(1)? != 0 {
                gb.skip(4)?;
            }
            if i == 0 {
                s.level = lvl;
                s.tier = tier;
            }
        }
    }
    let wb = gb.bits(4)? as usize;
    let hb = gb.bits(4)? as usize;
    gb.skip(wb + 1)?;
    gb.skip(hb + 1)?;
    if !reduced && gb.bits(1)? != 0 {
        gb.skip(7)?;
    }
    gb.skip(3)?;
    if !reduced {
        gb.skip(4)?;
        let order_hint = gb.bits(1)? != 0;
        if order_hint {
            gb.skip(2)?;
        }
        let force_sct = if gb.bits(1)? != 0 { 2 } else { gb.bits(1)? };
        if force_sct != 0 && gb.bits(1)? == 0 {
            gb.skip(1)?;
        }
        if order_hint {
            gb.skip(3)?;
        }
    }
    gb.skip(3)?;
    // parse_color_config
    let high = gb.bits(1)?;
    let twelve = if s.profile == 2 && high != 0 { gb.bits(1)? } else { 0 };
    s.bitdepth = 8 + high * 2 + twelve * 2;
    s.monochrome = if s.profile == 1 { 0 } else { gb.bits(1)? };
    let (mut cp, mut tc, mut mc) = (2, 2, 2);
    if gb.bits(1)? != 0 {
        cp = gb.bits(8)?;
        tc = gb.bits(8)?;
        mc = gb.bits(8)?;
    }
    s.color = [cp, tc, mc, 1];
    if s.monochrome != 0 {
        s.color[3] = gb.bits(1)?;
        s.ss_x = 1;
        s.ss_y = 1;
        s.chroma_pos = 0;
    } else if cp == 1 && tc == 13 && mc == 0 {
        s.ss_x = 0;
        s.ss_y = 0;
        gb.skip(1)?;
    } else {
        s.color[3] = gb.bits(1)?;
        if s.profile == 0 {
            s.ss_x = 1;
            s.ss_y = 1;
        } else if s.profile == 1 {
            s.ss_x = 0;
            s.ss_y = 0;
        } else if twelve != 0 {
            s.ss_x = gb.bits(1)?;
            s.ss_y = if s.ss_x != 0 { gb.bits(1)? } else { 0 };
        } else {
            s.ss_x = 1;
            s.ss_y = 0;
        }
        if s.ss_x != 0 && s.ss_y != 0 {
            s.chroma_pos = gb.bits(2)?;
        }
        gb.skip(1)?;
    }
    gb.skip(1)?; // film_grain_params_present
    if gb.left() != 0 {
        return None;
    }
    Some(s)
}

/// The colour description of the sequence header in an av1C (`configOBUs`), as FFmpeg's AV1
/// parser exports it while probing a stream (libavcodec/av1_parser.c): primaries, transfer,
/// matrix and range (1 limited, 2 full).
pub(crate) fn av1_color_from_av1c(av1c: &[u8]) -> Option<[u64; 4]> {
    let mut obus = av1c.get(4..)?;
    while !obus.is_empty() {
        let (total, start, ty) = parse_obu_header(obus)?;
        if ty == 1 {
            let s = parse_av1_sequence_header(&obus[start..total])?;
            let [cp, tc, mc, r] = s.color;
            return Some([cp as u64, tc as u64, mc as u64, if r != 0 { 2 } else { 1 }]);
        }
        obus = &obus[total..];
    }
    None
}

/// UIDs: random as ffmpeg's (seeded from the OS's hasher keys and the clock).
struct Rng(u64);

impl Rng {
    fn new() -> Rng {
        let mut h = std::collections::hash_map::RandomState::new().build_hasher();
        h.write_u128(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0));
        Rng(h.finish())
    }

    /// SplitMix64.
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E3779B97F4A7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58476D1CE4E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D049BB133111EB);
        z ^ (z >> 31)
    }
}
