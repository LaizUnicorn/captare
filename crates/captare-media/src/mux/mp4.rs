//! MP4 muxer: H.264 (avc1), HEVC (hvc1 / hev1), AAC, MP3 and Opus in an ISO base media file,
//! with the plain layout (ftyp, free, mdat, moov) or `+faststart` (moov moved before the
//! media data once it is written).
//!
//! Follows FFmpeg's libavformat/movenc.c (`mov_init`, `mov_write_header`,
//! `ff_mov_write_packet`, `mov_write_trailer` and the box writers they call, MP4 mode only),
//! libavformat/mux.c (`ff_interleave_packet_per_dts`, the packet checks and
//! `guess_pkt_duration`), libavformat/hevc.c (`ff_isom_write_hvcc` for hvcC input) and
//! libavformat/avc.c (`ff_isom_write_avcc` for avcC input).
//!
//! Rust port of FFmpeg (LGPL-2.1-or-later), see NOTICE.
//!
//! Not ported: fragmented output, QuickTime (`mov`) mode, edit-list-less mode, chapters,
//! timecode and hint tracks, encryption, metadata other than the encoding tool, codecs
//! other than the ones above, Annex B extradata (the crate's convention is avcC / hvcC).

use std::collections::VecDeque;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;

use anyhow::{Context, Result, bail, ensure};

use crate::types::{Codec, Packet, Rational, Round, Track, TrackKind, rescale, rescale_q, rescale_rnd};

/// FFmpeg's `MOV_TIMESCALE`.
const MOV_TIMESCALE: i64 = 1000;
/// `AV_TIME_BASE`.
const AV_TIME_BASE: i64 = 1_000_000;
/// mux.c's default `max_interleave_delta` (10 s).
const MAX_INTERLEAVE_DELTA: i64 = 10_000_000;
/// The identity matrix written in mvhd / tkhd.
const MATRIX: [u32; 9] = [0x0001_0000, 0, 0, 0, 0x0001_0000, 0, 0, 0, 0x4000_0000];

/// Colour description written as an `nclx` colr box (ISO/IEC 23091-2 code points, as
/// FFmpeg's `color_primaries` / `color_trc` / `color_space`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ColorInfo {
    pub primaries: u16,
    pub transfer: u16,
    pub matrix: u16,
    pub full_range: bool,
}

/// What an encoder reported as its coded picture buffer (FFmpeg's `AVCPBProperties`, written
/// by encoders such as libx264 as stream side data). It changes the bit rates in esds / btrt.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CpbProperties {
    pub max_bitrate: u64,
    pub avg_bitrate: u64,
    /// In bits.
    pub buffer_size: u64,
}

/// Field order (FFmpeg's `AVFieldOrder`), written as a `fiel` box for HEVC when known.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FieldOrder {
    Progressive,
    /// Top field first, top coded first.
    Tt,
    /// Bottom field first, bottom coded first.
    Bb,
    /// Top coded first, bottom displayed first.
    Tb,
    /// Bottom coded first, top displayed first.
    Bt,
}

/// Per-track values FFmpeg takes from the stream's codec parameters and metadata.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Mp4TrackOptions {
    /// Sample (pixel) aspect ratio; written as pasp (and widens tkhd) when set.
    pub sample_aspect_ratio: Option<Rational>,
    /// Written as colr when all three code points are specified (not 2).
    pub color: Option<ColorInfo>,
    /// HEVC only: written as fiel when known.
    pub field_order: Option<FieldOrder>,
    /// The sample entry's compressor name (FFmpeg: the stream's "encoder" metadata); at most
    /// 31 bytes are written.
    pub compressor_name: String,
    /// The codec's nominal bit rate (FFmpeg's `codecpar->bit_rate`), 0 when unknown.
    pub bit_rate: u64,
    pub cpb: Option<CpbProperties>,
    /// ISO 639-2 code, "und" when empty.
    pub language: String,
    /// The hdlr name; "VideoHandler" / "SoundHandler" when empty.
    pub handler_name: String,
    /// VP9 only, and needed there: the contents of the source's vpcC box.
    pub vpcc: Vec<u8>,
}

/// Muxer settings.
#[derive(Debug, Clone, PartialEq)]
pub struct Mp4Options {
    /// `-movflags +faststart`.
    pub faststart: bool,
    /// Sample entry name for HEVC: `hvc1` (what Captare passes with `-tag:v hvc1`) or `hev1`.
    pub hevc_tag: [u8; 4],
    /// The ©too tag; FFmpeg writes "Lavf<version>" unless bitexact (None: an empty ilst, as
    /// with `-fflags +bitexact`).
    pub encoding_tool: Option<String>,
    /// Creation time in seconds since 1970 (FFmpeg's `creation_time` metadata); 0 when None.
    pub creation_time: Option<u64>,
    /// Per-track settings, indexed like the tracks; missing entries use the defaults.
    pub tracks: Vec<Mp4TrackOptions>,
}

impl Default for Mp4Options {
    fn default() -> Self {
        Mp4Options { faststart: false, hevc_tag: *b"hvc1", encoding_tool: Some("Captare".into()), creation_time: None, tracks: Vec::new() }
    }
}

/// Per-packet details FFmpeg carries in packet flags and side data, which [`Packet`] has no
/// room for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PacketExtra {
    /// Samples at the end of an audio packet that are not to be played: the discard padding
    /// of `AV_PKT_DATA_SKIP_SAMPLES`, which encoders and the mov demuxer attach to the last
    /// packet. The edit list then ends that much earlier, as with movenc. None: no side data.
    pub discard_padding: Option<u32>,
    /// `AV_PKT_FLAG_DISPOSABLE`: no other frame references this one (written as sdtp).
    pub disposable: bool,
    /// `AV_PKT_FLAG_DISCARD`: the source's edit list hides this one. The edit list written
    /// ends before it (when nothing shown follows), as with movenc.
    pub hidden: bool,
}

/// One written sample (FFmpeg's `MOVIentry`).
#[derive(Debug, Clone)]
struct Entry {
    pos: u64,
    size: u32,
    dts: i64,
    cts: i64,
    sync: bool,
    disposable: bool,
    chunk_num: u32,
    samples_in_chunk: u32,
}

#[derive(Debug)]
struct MovTrack {
    track: Track,
    opts: Mp4TrackOptions,
    tag: [u8; 4],
    timescale: i64,
    track_id: u32,
    language: u16,
    enabled: bool,
    entries: Vec<Entry>,
    chunk_count: u32,
    start_dts: Option<i64>,
    start_cts: Option<i64>,
    end_pts: Option<i64>,
    elst_end_pts: Option<i64>,
    track_duration: i64,
    has_keyframes: u32,
    has_disposable: u32,
    has_ctts: bool,
    sample_count: u32,
    data_offset: i64,
    /// Last dts seen by `write_packet` (mux.c's `cur_dts` check), in the track timescale.
    cur_dts: Option<i64>,
    nb_frames: u64,
}

impl MovTrack {
    fn is_video(&self) -> bool {
        self.track.is_video()
    }

    fn is_audio(&self) -> bool {
        self.track.is_audio()
    }

    fn width(&self) -> u32 {
        match self.track.kind {
            TrackKind::Video { width, .. } => width,
            _ => 0,
        }
    }

    fn height(&self) -> u32 {
        match self.track.kind {
            TrackKind::Video { height, .. } => height,
            _ => 0,
        }
    }

    fn sample_rate(&self) -> u32 {
        match self.track.kind {
            TrackKind::Audio { sample_rate, .. } => sample_rate,
            _ => 0,
        }
    }

    fn channels(&self) -> u16 {
        match self.track.kind {
            TrackKind::Audio { channels, .. } => channels,
            _ => 0,
        }
    }

    /// `co64_required`.
    fn co64_required(&self) -> bool {
        self.entries.last().is_some_and(|e| e.pos as i64 + self.data_offset > u32::MAX as i64)
    }

    /// `get_cluster_duration`.
    fn cluster_duration(&self, i: usize) -> i64 {
        if i >= self.entries.len() {
            return 0;
        }
        let next = if i + 1 == self.entries.len() { self.track_duration + self.start_dts.unwrap_or(0) } else { self.entries[i + 1].dts };
        next - self.entries[i].dts
    }

    /// `get_pts_range`.
    fn pts_range(&self, elst: bool, mdhd: bool) -> (i64, i64) {
        if !mdhd
            && let (Some(end), Some(sd), Some(sc)) = (self.end_pts, self.start_dts, self.start_cts)
        {
            return (sd + sc, if elst { self.elst_end_pts.unwrap_or(end) } else { end });
        }
        (0, self.track_duration)
    }

    /// `calc_samples_pts_duration`.
    fn samples_pts_duration(&self) -> i64 {
        let (s, e) = self.pts_range(false, true);
        e - s
    }

    /// `calc_pts_duration` with an edit list (start is 0).
    fn pts_duration(&self) -> i64 {
        let (_, e) = self.pts_range(false, false);
        e
    }

    /// `calc_elst_duration`.
    fn elst_duration(&self) -> i64 {
        let (s, e) = self.pts_range(true, false);
        e - s
    }

    /// `calculate_mpeg4_bit_rates`: (buffer size, max, avg).
    fn bit_rates(&self) -> (u32, u32, u32) {
        let mut avg: u32 = if self.track_duration == 0 {
            0
        } else {
            let size: u64 = self.entries.iter().map(|e| e.size as u64).sum();
            ((size as u128 * 8 * self.timescale as u128) / self.track_duration as u128) as u32
        };
        let props = self.opts.cpb;
        if avg == 0 {
            if let Some(p) = props.filter(|p| p.avg_bitrate != 0) {
                avg = p.avg_bitrate as u32;
            } else if self.opts.bit_rate != 0 {
                avg = self.opts.bit_rate as u32;
            } else if let Some(p) = props.filter(|p| p.max_bitrate != 0) {
                avg = p.max_bitrate as u32;
            }
        }
        let mut max = (self.opts.bit_rate.max(avg as u64)) as u32;
        let mut buffer = 0;
        if let Some(p) = props {
            if p.avg_bitrate == 0 {
                avg = 0;
            }
            max = (max as u64).max(p.max_bitrate) as u32;
            buffer = (p.buffer_size / 8) as u32;
        }
        (buffer, max, avg)
    }
}

/// Writes an MP4 file. Packets go in with [`Mp4Writer::write_packet`] (each track in dts
/// order; tracks may be interleaved any way, like `av_interleaved_write_frame`), then
/// [`Mp4Writer::finish`] writes the index.
/// The flavour of the file, as FFmpeg picks its muxer by file name: `mp4` (.mp4, and here also
/// .mov), `ipod` (.m4a, .m4v, .m4b) or `3gp` (.3gp). They differ in the ftyp brands, btrt,
/// colr, the iPod uuid box and the user data.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Mp4Flavor {
    #[default]
    Mp4,
    Ipod,
    ThreeGp,
}

pub struct Mp4Writer<W: Read + Write + Seek> {
    out: W,
    flavor: Mp4Flavor,
    tracks: Vec<MovTrack>,
    options: Mp4Options,
    movie_timescale: i64,
    time: u64,
    /// Position of the mdat size field.
    mdat_pos: u64,
    mdat_size: u64,
    reserved_header_pos: u64,
    /// The interleaving queue (mux.c's `packet_buffer`), packets already in track timescales.
    /// Each with the discard padding given to `write_packet_trimmed`.
    queue: VecDeque<(Packet, PacketExtra)>,
    queued: Vec<usize>,
    /// Display matrices for tkhd (`AV_PKT_DATA_DISPLAYMATRIX`), per track.
    display_matrix: Vec<Option<[i32; 9]>>,
    /// `-avoid_negative_ts make_zero`: `Some(None)` until the first written packet decided
    /// the per-track offsets (mux.c `handle_avoid_negative_ts`), `None` when off.
    make_zero: Option<Option<Vec<i64>>>,
}

impl Mp4Writer<File> {
    /// Creates (or truncates) `path`. The file is opened for reading too, which faststart
    /// needs.
    pub fn create(path: impl AsRef<Path>, tracks: &[Track], options: Mp4Options) -> Result<Mp4Writer<File>> {
        let path = path.as_ref();
        let f = File::options().read(true).write(true).create(true).truncate(true).open(path).with_context(|| format!("creating {}", path.display()))?;
        Mp4Writer::new(f, tracks, options)
    }

    /// [`Mp4Writer::create`] for another flavour (FFmpeg's `ipod` / `3gp` muxers).
    pub fn create_flavored(path: impl AsRef<Path>, tracks: &[Track], options: Mp4Options, flavor: Mp4Flavor) -> Result<Mp4Writer<File>> {
        let path = path.as_ref();
        let f = File::options().read(true).write(true).create(true).truncate(true).open(path).with_context(|| format!("creating {}", path.display()))?;
        Mp4Writer::new_flavored(f, tracks, options, flavor)
    }
}

impl<W: Read + Write + Seek> Mp4Writer<W> {
    /// `mov_init` + `mov_write_header`: writes ftyp and the mdat header.
    pub fn new(out: W, tracks: &[Track], options: Mp4Options) -> Result<Mp4Writer<W>> {
        Mp4Writer::new_flavored(out, tracks, options, Mp4Flavor::Mp4)
    }

    /// [`Mp4Writer::new`] for another flavour (FFmpeg's `ipod` / `3gp` muxers).
    pub fn new_flavored(mut out: W, tracks: &[Track], options: Mp4Options, flavor: Mp4Flavor) -> Result<Mp4Writer<W>> {
        ensure!(!tracks.is_empty(), "mp4: no tracks");
        if flavor != Mp4Flavor::Mp4 {
            // codec_ipod_tags / codec_3gp_tags: of the codecs here only H.264 and AAC
            for t in tracks {
                ensure!(matches!(t.codec, Codec::H264 | Codec::Aac), "mp4: Could not find tag for codec {} in stream, codec not currently supported in container", t.codec.name());
            }
        }
        ensure!(&options.hevc_tag == b"hvc1" || &options.hevc_tag == b"hev1", "mp4: HEVC tag must be hvc1 or hev1");

        // movie timescale: gcd of the tracks' time bases (av_gcd_q), at least 1000
        let mut q = Rational::new(0, 1);
        let mut have = true;
        for t in tracks {
            ensure!(t.time_base.num > 0 && t.time_base.den > 0, "mp4: bad time base {}", t.time_base);
            if have {
                match gcd_q(q, t.time_base, i32::MAX as i64) {
                    Some(g) => q = g,
                    None => have = false,
                }
            }
        }
        // av_gcd_q returns its default {1, 0} when the lcm is too large; den 0 then means 1000
        let movie_timescale = if have && q.den != 0 { q.den.max(MOV_TIMESCALE) } else { MOV_TIMESCALE };

        let mut mtracks = Vec::with_capacity(tracks.len());
        for (i, t) in tracks.iter().enumerate() {
            let opts = options.tracks.get(i).cloned().unwrap_or_default();
            let tag: [u8; 4] = match t.codec {
                Codec::H264 => *b"avc1",
                Codec::Hevc => options.hevc_tag,
                Codec::Av1 => *b"av01",
                Codec::Vp9 if !opts.vpcc.is_empty() => *b"vp09",
                Codec::Aac | Codec::Mp3 => *b"mp4a",
                Codec::Opus => *b"Opus",
                c => bail!("mp4: codec {} not supported by this muxer (track {i})", c.name()),
            };
            let timescale = match &t.kind {
                TrackKind::Video { width, height, .. } => {
                    ensure!(t.codec.is_video(), "mp4: track {i}: video kind with audio codec");
                    ensure!(*width <= 65535 && *height <= 65535, "Resolution {width}x{height} too large for mov/mp4");
                    let mut ts = t.time_base.den;
                    while ts < 10000 {
                        ts *= 2;
                    }
                    ts
                }
                TrackKind::Audio { sample_rate, channels } => {
                    ensure!(!t.codec.is_video(), "mp4: track {i}: audio kind with video codec");
                    ensure!(*sample_rate > 0 && *channels > 0, "mp4: track {i}: bad audio parameters");
                    if t.codec == Codec::Mp3 && *sample_rate < 16000 {
                        bail!("track {i}: muxing mp3 at {sample_rate}hz is not standard");
                    }
                    *sample_rate as i64
                }
                TrackKind::Other => bail!("mp4: track {i}: only audio and video tracks are supported"),
            };
            ensure!(timescale <= i32::MAX as i64, "mp4: track {i}: time scale {timescale} too large");
            match t.codec {
                Codec::H264 | Codec::Hevc => ensure!(t.extradata.first() == Some(&1), "mp4: track {i}: {} extradata must be an {} record", t.codec.name(), if t.codec == Codec::H264 { "avcC" } else { "hvcC" }),
                Codec::Opus => ensure!(t.extradata.len() >= 19, "mp4: track {i}: Opus needs its OpusHead as extradata"),
                _ => {}
            }
            let language = iso639_to_lang(if opts.language.is_empty() { "und" } else { &opts.language });
            mtracks.push(MovTrack {
                track: t.clone(),
                opts,
                tag,
                timescale,
                track_id: i as u32 + 1,
                language,
                enabled: false,
                entries: Vec::new(),
                chunk_count: 0,
                start_dts: None,
                start_cts: None,
                end_pts: None,
                elst_end_pts: None,
                track_duration: 0,
                has_keyframes: 0,
                has_disposable: 0,
                has_ctts: false,
                sample_count: 0,
                data_offset: 0,
                cur_dts: None,
                nb_frames: 0,
            });
        }
        // enable_tracks: the first track of each type (no dispositions here)
        for want_video in [true, false] {
            if let Some(t) = mtracks.iter_mut().find(|t| t.is_video() == want_video) {
                t.enabled = true;
            }
        }

        let time = options.creation_time.map(|t| t + 0x7C25_B080).unwrap_or(0);
        let start = out.stream_position()?;
        let mut w = Mp4Writer { out, flavor, tracks: mtracks, options, movie_timescale, time, mdat_pos: 0, mdat_size: 0, reserved_header_pos: start, queue: VecDeque::new(), queued: vec![0; tracks.len()], display_matrix: vec![None; tracks.len()], make_zero: None };

        let ftyp = w.ftyp();
        w.out.write_all(&ftyp)?;
        w.reserved_header_pos = w.out.stream_position()?;
        // mov_write_mdat_tag: 8-byte placeholder for a 64-bit size, then mdat
        w.out.write_all(&[0, 0, 0, 8])?;
        w.out.write_all(b"free")?;
        w.mdat_pos = w.out.stream_position()?;
        w.out.write_all(&[0, 0, 0, 0])?;
        w.out.write_all(b"mdat")?;
        Ok(w)
    }

    /// Adds one packet (times in its track's time base). Like `av_interleaved_write_frame`,
    /// packets are queued and written interleaved by dts across tracks.
    pub fn write_packet(&mut self, pkt: Packet) -> Result<()> {
        self.write_packet_ext(pkt, PacketExtra::default())
    }

    /// [`write_packet`](Self::write_packet) with the packet's flags and side data.
    pub fn write_packet_ext(&mut self, mut pkt: Packet, extra: PacketExtra) -> Result<()> {
        let ti = pkt.track;
        ensure!(ti < self.tracks.len(), "mp4: packet for track {ti}, have {}", self.tracks.len());
        if pkt.data.is_empty() {
            return Ok(()); // mov_write_single_packet discards empty packets
        }
        let t = &mut self.tracks[ti];
        // guess_pkt_duration (mux.c), in the track's own time base
        if pkt.duration < 0 {
            log::warn!("Packet with invalid duration {} in stream {ti}", pkt.duration);
            pkt.duration = 0;
        }
        if pkt.duration == 0 {
            pkt.duration = guess_duration(&t.track, &pkt.data);
        }
        // to the track timescale (the stream time base after avpriv_set_pts_info)
        let to = Rational::new(1, t.timescale);
        let from = t.track.time_base;
        if from != to {
            pkt.pts = rescale_q(pkt.pts, from, to);
            pkt.dts = rescale_q(pkt.dts, from, to);
            pkt.duration = rescale_q(pkt.duration, from, to);
        }
        // compute_muxer_pkt_fields' checks
        if let Some(cur) = t.cur_dts
            && cur >= pkt.dts
        {
            bail!("Application provided invalid, non monotonically increasing dts to muxer in stream {ti}: {cur} >= {}", pkt.dts);
        }
        if pkt.pts < pkt.dts {
            bail!("pts ({}) < dts ({}) in stream {ti}", pkt.pts, pkt.dts);
        }
        t.cur_dts = Some(pkt.dts);

        // ff_interleave_add_packet with interleave_compare_dts
        let last_same = self.queue.iter().rposition(|p| p.0.track == ti);
        let start = last_same.map(|i| i + 1).unwrap_or(0);
        let mut at = self.queue.len();
        for i in start..self.queue.len() {
            if self.before(&pkt, &self.queue[i].0) {
                at = i;
                break;
            }
        }
        self.queue.insert(at, (pkt, extra));
        self.queued[ti] += 1;
        while let Some((p, pad)) = self.interleave_pop(false) {
            self.write_shifted(p, pad)?;
        }
        Ok(())
    }

    /// Writes `matrix` (FFmpeg's display matrix side data, 16.16 / 2.30 fixed point) into
    /// the video track's tkhd instead of the identity, as movenc does when the stream has
    /// one. Ignored for other tracks, as by movenc.
    pub fn set_display_matrix(&mut self, track: usize, matrix: [i32; 9]) {
        if let Some(m) = self.display_matrix.get_mut(track) {
            *m = Some(matrix);
        }
    }

    /// `-avoid_negative_ts make_zero`: the timestamps are shifted so that the first packet
    /// written (or an earlier one still queued) starts at 0, as mux.c does for that option.
    /// Call before the first packet.
    pub fn set_avoid_negative_ts_make_zero(&mut self) {
        self.make_zero = Some(None);
    }

    /// `write_packet` in mux.c: `handle_avoid_negative_ts` (dts based, as for mov), then
    /// the muxer.
    fn write_shifted(&mut self, mut p: Packet, pad: PacketExtra) -> Result<()> {
        if let Some(state) = &self.make_zero {
            let offsets = match state {
                Some(o) => o.clone(),
                None => {
                    let mut ts = p.dts;
                    let mut tb = Rational::new(1, self.tracks[p.track].timescale);
                    for (q, _) in &self.queue {
                        let qtb = Rational::new(1, self.tracks[q.track].timescale);
                        if compare_ts(q.dts, qtb, ts, tb) < 0 {
                            ts = q.dts;
                            tb = qtb;
                        }
                    }
                    let o: Vec<i64> = if ts != 0 {
                        self.tracks.iter().map(|t| rescale_rnd(-ts, tb.num * t.timescale, tb.den, Round::Up)).collect()
                    } else {
                        vec![0; self.tracks.len()]
                    };
                    self.make_zero = Some(Some(o.clone()));
                    o
                }
            };
            let off = offsets[p.track];
            p.dts += off;
            p.pts += off;
        }
        self.write_single(p, pad)
    }

    /// `interleave_compare_dts(s, next, pkt)`: whether `pkt` goes before `next`.
    fn before(&self, pkt: &Packet, next: &Packet) -> bool {
        let a = Rational::new(1, self.tracks[next.track].timescale);
        let b = Rational::new(1, self.tracks[pkt.track].timescale);
        match compare_ts(next.dts, a, pkt.dts, b) {
            0 => pkt.track < next.track,
            c => c > 0,
        }
    }

    /// `ff_interleave_packet_per_dts`.
    fn interleave_pop(&mut self, mut flush: bool) -> Option<(Packet, PacketExtra)> {
        let stream_count = self.queued.iter().filter(|&&n| n > 0).count();
        if stream_count == self.tracks.len() {
            flush = true;
        }
        if !flush && let Some((top, _)) = self.queue.front() {
            let top_dts = rescale_q(top.dts, Rational::new(1, self.tracks[top.track].timescale), Rational::new(1, AV_TIME_BASE));
            let mut delta = i64::MIN;
            for (i, t) in self.tracks.iter().enumerate() {
                if self.queued[i] == 0 {
                    continue;
                }
                if let Some((last, _)) = self.queue.iter().rev().find(|p| p.0.track == i) {
                    let d = rescale_q(last.dts, Rational::new(1, t.timescale), Rational::new(1, AV_TIME_BASE));
                    delta = delta.max(d - top_dts);
                }
            }
            if delta > MAX_INTERLEAVE_DELTA {
                log::debug!("Delay between the first packet and last packet in the muxing queue is {delta} > {MAX_INTERLEAVE_DELTA}: forcing output");
                flush = true;
            }
        }
        if stream_count > 0 && flush {
            let p = self.queue.pop_front()?;
            self.queued[p.0.track] -= 1;
            Some(p)
        } else {
            None
        }
    }

    /// `mov_write_single_packet` + `ff_mov_write_packet` (non-fragmented, MP4).
    fn write_single(&mut self, mut pkt: Packet, extra: PacketExtra) -> Result<()> {
        let ti = pkt.track;
        let mut pts = Some(pkt.pts);
        {
            let t = &self.tracks[ti];
            // check_pkt
            let reference = if let Some(e) = t.entries.last() {
                e.dts
            } else if let Some(sd) = t.start_dts {
                sd + t.track_duration
            } else {
                pkt.dts
            };
            let duration = pkt.dts.wrapping_sub(reference) as u64;
            if pkt.dts < reference || duration >= i32::MAX as u64 {
                log::warn!("Packet duration: {duration} / dts: {} in stream {ti} is out of range", pkt.dts);
                pkt.dts = reference + 1;
                pts = None;
            }
            if pkt.duration < 0 || pkt.duration > i32::MAX as i64 {
                bail!("Application provided duration: {} in stream {ti} is invalid", pkt.duration);
            }
            if let Some(p) = pts {
                let d = (pkt.dts as u64).wrapping_sub(p as u64);
                if d != (d as i32) as i64 as u64 {
                    bail!("pts/dts pair unsupported");
                }
            }
            if matches!(t.track.codec, Codec::Aac) && pkt.data.len() > 2 && (u16::from_be_bytes([pkt.data[0], pkt.data[1]]) & 0xfff0) == 0xfff0 {
                if t.nb_frames == 0 {
                    bail!("Malformed AAC bitstream detected: ADTS headers must be stripped (aac_adtstoasc)");
                }
                log::warn!("aac bitstream error");
            }
        }

        // AV_PKT_DATA_SKIP_SAMPLES: the duration counted for the end of the edit list
        let mut duration = pkt.duration;
        if let Some(pad) = extra.discard_padding {
            let t = &self.tracks[ti];
            let sr = t.sample_rate() as i64;
            let frame = match t.track.codec {
                Codec::Aac if aac_frame_length_short(&t.track.extradata) => 960,
                Codec::Aac => 1024,
                Codec::Mp3 => 1152,
                Codec::Opus => 960,
                _ => 0,
            };
            if sr > 0 && frame > 0 {
                let tb = Rational::new(1, t.timescale);
                duration = rescale_q(frame, Rational::new(1, sr), tb).max(pkt.duration);
                pkt.duration = duration; // use_editlist
                duration -= rescale_q(pad as i64, Rational::new(1, sr), tb);
                ensure!(duration >= 0, "mp4: discard padding longer than the packet");
            }
        }

        if self.tracks[ti].track.codec == Codec::Av1 {
            pkt.data = crate::mux::mkv::av1_filter_obus(&pkt.data).context("mp4: invalid AV1 packet")?;
        }
        let size = pkt.data.len();
        ensure!(size <= u32::MAX as usize, "mp4: packet too large");
        let pos = self.out.stream_position()?;
        self.out.write_all(&pkt.data)?;
        let t = &mut self.tracks[ti];
        t.nb_frames += 1;
        let mut entry = Entry { pos, size: size as u32, dts: pkt.dts, cts: 0, sync: false, disposable: false, chunk_num: 0, samples_in_chunk: 1 };
        if t.start_dts.is_none() {
            t.start_dts = Some(pkt.dts);
        }
        let start_dts = t.start_dts.unwrap_or(pkt.dts);
        t.track_duration = pkt.dts - start_dts + pkt.duration;
        let pts = match pts {
            Some(p) => p,
            None => {
                log::warn!("pts has no value");
                pkt.dts
            }
        };
        if pkt.dts != pts {
            t.has_ctts = true;
        }
        entry.cts = pts - pkt.dts;
        if t.start_cts.is_none() || (pkt.dts <= 0 && t.start_cts.unwrap_or(0) > entry.cts) {
            t.start_cts = Some(entry.cts);
        }
        let end = entry.dts + entry.cts + duration;
        t.end_pts = Some(match t.end_pts {
            None => end,
            Some(e) => e.max(end),
        });
        if !extra.hidden {
            t.elst_end_pts = t.end_pts;
        }
        if pkt.keyframe {
            entry.sync = true;
            t.has_keyframes += 1;
        }
        if extra.disposable {
            entry.disposable = true;
            t.has_disposable += 1;
        }
        t.entries.push(entry);
        t.sample_count += 1;
        self.mdat_size += size as u64;
        Ok(())
    }

    /// `mov_write_trailer`: flushes the queue, fixes the mdat size, writes moov (moving it
    /// to the front with faststart). Returns the output.
    pub fn finish(mut self) -> Result<W> {
        while let Some((p, pad)) = self.interleave_pop(true) {
            self.write_shifted(p, pad)?;
        }
        let moov_pos = self.out.stream_position()?;
        // mov_write_mdat_size
        if self.mdat_size + 8 <= u32::MAX as u64 {
            self.out.seek(SeekFrom::Start(self.mdat_pos))?;
            self.out.write_all(&((self.mdat_size + 8) as u32).to_be_bytes())?;
        } else {
            self.out.seek(SeekFrom::Start(self.mdat_pos - 8))?;
            self.out.write_all(&1u32.to_be_bytes())?;
            self.out.write_all(b"mdat")?;
            self.out.write_all(&(self.mdat_size + 16).to_be_bytes())?;
        }
        if self.options.faststart {
            // shift_data / compute_moov_size
            let size1 = self.moov()?.len() as i64;
            for t in &mut self.tracks {
                t.data_offset += size1;
            }
            let size2 = self.moov()?.len() as i64;
            if size2 != size1 {
                for t in &mut self.tracks {
                    t.data_offset += size2 - size1;
                }
            }
            shift_data(&mut self.out, self.reserved_header_pos, moov_pos, size2 as u64)?;
            let moov = self.moov()?;
            ensure!(moov.len() as i64 == size2, "mp4: moov size changed while moving it");
            self.out.seek(SeekFrom::Start(self.reserved_header_pos))?;
            self.out.write_all(&moov)?;
        } else {
            let moov = self.moov()?;
            self.out.seek(SeekFrom::Start(moov_pos))?;
            self.out.write_all(&moov)?;
        }
        self.out.seek(SeekFrom::End(0))?;
        self.out.flush()?;
        Ok(self.out)
    }

    /// `mov_write_ftyp_tag` for the MP4, iPod and 3GP modes.
    fn ftyp(&self) -> Vec<u8> {
        let has_h264 = self.tracks.iter().any(|t| t.track.codec == Codec::H264);
        let has_video = self.tracks.iter().any(|t| t.track.is_video());
        let (major, minor): (&[u8; 4], u32) = match self.flavor {
            Mp4Flavor::Mp4 => (b"isom", 0x200),
            Mp4Flavor::Ipod => (if has_video { b"M4V " } else { b"M4A " }, 0x200),
            Mp4Flavor::ThreeGp if has_h264 => (b"3gp6", 0x100),
            Mp4Flavor::ThreeGp => (b"3gp4", 0x200),
        };
        let mut b = Buf::default();
        let p = b.start(b"ftyp");
        b.fourcc(major);
        b.u32(minor);
        b.fourcc(major);
        if self.flavor != Mp4Flavor::Mp4 {
            b.fourcc(b"isom");
        }
        if self.tracks.iter().any(|t| t.track.codec == Codec::Av1) {
            b.fourcc(b"av01");
        }
        b.fourcc(b"iso2");
        if has_h264 {
            b.fourcc(b"avc1");
        }
        if self.flavor == Mp4Flavor::Mp4 {
            b.fourcc(b"mp41");
        }
        b.end(p);
        b.0
    }

    /// `mov_write_moov_tag` (builds chunks the first time).
    fn moov(&mut self) -> Result<Vec<u8>> {
        for t in &mut self.tracks {
            if !t.entries.is_empty() {
                build_chunks(t);
            }
        }
        let mut b = Buf::default();
        let p = b.start(b"moov");
        self.mvhd(&mut b);
        for i in 0..self.tracks.len() {
            if !self.tracks[i].entries.is_empty() {
                self.trak(&mut b, i)?;
            }
        }
        self.udta(&mut b);
        b.end(p);
        Ok(b.0)
    }

    fn mvhd(&self, b: &mut Buf) {
        let mut max_len = 0i64;
        let mut max_id = 1u32;
        for t in &self.tracks {
            if !t.entries.is_empty() {
                let len = rescale_rnd(t.pts_duration(), self.movie_timescale, t.timescale, Round::Up);
                max_len = max_len.max(len);
                max_id = max_id.max(t.track_id);
            }
        }
        let version = if max_len < i32::MAX as i64 { 0 } else { 1 };
        let p = b.start_full(b"mvhd", version, 0);
        b.time(version, self.time);
        b.time(version, self.time);
        b.u32(self.movie_timescale as u32);
        b.time(version, max_len as u64);
        b.u32(0x0001_0000);
        b.u16(0x0100);
        b.zeros(10);
        for m in MATRIX {
            b.u32(m);
        }
        b.zeros(24);
        b.u32(max_id + 1);
        b.end(p);
    }

    fn trak(&self, b: &mut Buf, i: usize) -> Result<()> {
        let t = &self.tracks[i];
        let p = b.start(b"trak");
        self.tkhd(b, t);
        if t.start_dts.is_some() {
            self.edts(b, t);
        }
        // mdia
        let pm = b.start(b"mdia");
        let duration = t.samples_pts_duration();
        let version = if duration < i32::MAX as i64 { 0 } else { 1 };
        let ph = b.start_full(b"mdhd", version, 0);
        b.time(version, self.time);
        b.time(version, self.time);
        b.u32(t.timescale as u32);
        b.time(version, if t.entries.is_empty() { 0 } else { duration as u64 });
        b.u16(t.language);
        b.u16(0);
        b.end(ph);
        hdlr(b, t);
        let pi = b.start(b"minf");
        if t.is_video() {
            let pv = b.start_full(b"vmhd", 0, 1);
            b.zeros(8);
            b.end(pv);
        } else {
            let ps = b.start_full(b"smhd", 0, 0);
            b.zeros(4);
            b.end(ps);
        }
        let pd = b.start(b"dinf");
        let pr = b.start_full(b"dref", 0, 0);
        b.u32(1);
        let pu = b.start_full(b"url ", 0, 1);
        b.end(pu);
        b.end(pr);
        b.end(pd);
        self.stbl(b, t)?;
        b.end(pi);
        b.end(pm);
        b.end(p);
        Ok(())
    }

    fn tkhd(&self, b: &mut Buf, t: &MovTrack) {
        let duration = rescale_rnd(t.pts_duration(), self.movie_timescale, t.timescale, Round::Up);
        let version = if duration < i32::MAX as i64 { 0 } else { 1 };
        let flags = 2 | if t.enabled { 1 } else { 0 };
        let p = b.start_full(b"tkhd", version, flags);
        b.time(version, self.time);
        b.time(version, self.time);
        b.u32(t.track_id);
        b.u32(0);
        b.time(version, if t.entries.is_empty() { 0 } else { duration as u64 });
        b.zeros(8);
        b.u16(0); // layer
        b.u16(if t.is_video() { 0 } else { 1 }); // alternate group = codec type
        b.u16(if t.is_audio() { 0x0100 } else { 0 });
        b.u16(0);
        match self.display_matrix.get(t.track_id as usize - 1).copied().flatten().filter(|_| t.is_video()) {
            Some(m) => {
                for x in m {
                    b.u32(x as u32);
                }
            }
            None => {
                for m in MATRIX {
                    b.u32(m);
                }
            }
        }
        if t.is_video() {
            let w = t.width() as i64;
            let mut w1616 = match t.opts.sample_aspect_ratio {
                Some(sar) if sar.den > 0 => rescale(sar.num, w * 0x10000, sar.den),
                _ => 0,
            };
            if w1616 == 0 || w1616 > u32::MAX as i64 {
                w1616 = w * 0x10000;
            }
            if w1616 > u32::MAX as i64 {
                log::warn!("track width is too large");
                w1616 = 0;
            }
            b.u32(w1616 as u32);
            b.u32(t.height() * 0x10000);
        } else {
            b.u32(0);
            b.u32(0);
        }
        b.end(p);
    }

    /// `mov_write_edts_tag`.
    fn edts(&self, b: &mut Buf, t: &MovTrack) {
        let mut duration = rescale_rnd(t.elst_duration(), self.movie_timescale, t.timescale, Round::Up);
        let mut version = if duration < i32::MAX as i64 { 0 } else { 1 };
        let mut start_ct = t.start_cts.unwrap_or(0);
        let mut start_dts = t.start_dts.unwrap_or(0);
        if let Some(e0) = t.entries.first()
            && (start_dts != e0.dts || (start_ct != e0.cts && e0.dts >= 0))
        {
            start_dts = e0.dts;
            start_ct = e0.cts;
        }
        let delay = rescale_rnd(start_dts + start_ct, self.movie_timescale, t.timescale, Round::Down);
        if delay >= i32::MAX as i64 {
            version = 1;
        }
        let entry_count = 1 + (delay > 0) as u32;
        let p = b.start(b"edts");
        let pe = b.start_full(b"elst", version, 0);
        b.u32(entry_count);
        if delay > 0 {
            b.var(version, delay as u64);
            b.var(version, u64::MAX); // -1
            b.u32(0x0001_0000);
        } else {
            start_ct = -start_dts.min(0);
            duration += delay;
        }
        b.var(version, duration as u64);
        b.var(version, start_ct as u64);
        b.u32(0x0001_0000);
        b.end(pe);
        b.end(p);
    }

    fn stbl(&self, b: &mut Buf, t: &MovTrack) -> Result<()> {
        let p = b.start(b"stbl");
        // stsd
        let ps = b.start_full(b"stsd", 0, 0);
        b.u32(1);
        if t.is_video() {
            self.video_entry(b, t)?;
        } else {
            self.audio_entry(b, t)?;
        }
        b.end(ps);
        // stts
        let mut stts: Vec<(u32, u32)> = Vec::new();
        for i in 0..t.entries.len() {
            let d = t.cluster_duration(i);
            ensure!((0..=i32::MAX as i64).contains(&d), "mp4: sample duration {d} out of range");
            let d = d as u32;
            match stts.last_mut() {
                Some(last) if i > 0 && last.1 == d => last.0 += 1,
                _ => stts.push((1, d)),
            }
        }
        let pt = b.start_full(b"stts", 0, 0);
        b.u32(stts.len() as u32);
        for (c, d) in &stts {
            b.u32(*c);
            b.u32(*d);
        }
        b.end(pt);
        // stss
        if t.is_video() && t.has_keyframes > 0 && (t.has_keyframes as usize) < t.entries.len() {
            let pk = b.start_full(b"stss", 0, 0);
            b.u32(t.has_keyframes);
            for (i, e) in t.entries.iter().enumerate() {
                if e.sync {
                    b.u32(i as u32 + 1);
                }
            }
            b.end(pk);
        }
        // sdtp (mov_write_sdtp_tag)
        if t.is_video() && t.has_disposable > 0 && !t.entries.is_empty() {
            let pk = b.start_full(b"sdtp", 0, 0);
            for e in &t.entries {
                let dependent = if e.sync { 2 } else { 1 };
                let reference = if e.disposable { 2 } else { 0 };
                b.u8((dependent << 4) | (reference << 2));
            }
            b.end(pk);
        }
        // ctts
        if t.is_video() && t.has_ctts && !t.entries.is_empty() {
            let mut ctts: Vec<(u32, i64)> = vec![(1, t.entries[0].cts)];
            for e in &t.entries[1..] {
                let last = ctts.last_mut().unwrap_or_else(|| unreachable!());
                if e.cts == last.1 {
                    last.0 += 1;
                } else {
                    ctts.push((1, e.cts));
                }
            }
            let pc = b.start_full(b"ctts", 0, 0);
            b.u32(ctts.len() as u32);
            for (c, o) in &ctts {
                b.u32(*c);
                b.u32(*o as u32);
            }
            b.end(pc);
        }
        // stsc
        let pc = b.start_full(b"stsc", 0, 0);
        let count_pos = b.0.len();
        b.u32(0);
        let mut n = 0u32;
        let mut old: Option<u32> = None;
        for e in &t.entries {
            if e.chunk_num != 0 && old != Some(e.samples_in_chunk) {
                b.u32(e.chunk_num);
                b.u32(e.samples_in_chunk);
                b.u32(1);
                old = Some(e.samples_in_chunk);
                n += 1;
            }
        }
        b.0[count_pos..count_pos + 4].copy_from_slice(&n.to_be_bytes());
        b.end(pc);
        // stsz
        let pz = b.start_full(b"stsz", 0, 0);
        let equal = t.entries.windows(2).all(|w| w[0].size == w[1].size);
        if equal && !t.entries.is_empty() {
            b.u32(t.entries[0].size.max(1));
            b.u32(t.entries.len() as u32);
        } else {
            b.u32(0);
            b.u32(t.entries.len() as u32);
            for e in &t.entries {
                b.u32(e.size);
            }
        }
        b.end(pz);
        // stco / co64
        let co64 = t.co64_required();
        let po = b.start_full(if co64 { b"co64" } else { b"stco" }, 0, 0);
        b.u32(t.chunk_count);
        for e in &t.entries {
            if e.chunk_num == 0 {
                continue;
            }
            let off = e.pos as i64 + t.data_offset;
            if co64 {
                b.u64(off as u64);
            } else {
                b.u32(off as u32);
            }
        }
        b.end(po);
        if matches!(t.track.codec, Codec::Aac | Codec::Opus) {
            preroll_atoms(b, t)?;
        }
        b.end(p);
        Ok(())
    }

    /// `mov_write_video_tag` (MP4 mode).
    fn video_entry(&self, b: &mut Buf, t: &MovTrack) -> Result<()> {
        let p = b.start(&t.tag);
        b.zeros(6);
        b.u16(1); // data reference index
        b.u16(0); // version
        b.u16(0); // revision
        b.zeros(12);
        b.u16(t.width() as u16);
        b.u16(t.height() as u16);
        b.u32(0x0048_0000);
        b.u32(0x0048_0000);
        b.u32(0);
        b.u16(1);
        let mut name = t.opts.compressor_name.as_bytes().to_vec();
        name.truncate(31); // av_strlcpy into 32 bytes
        b.u8(name.len() as u8);
        name.resize(31, 0);
        b.0.extend_from_slice(&name);
        b.u16(0x18);
        b.u16(0xffff);
        match t.track.codec {
            Codec::H264 => {
                let pa = b.start(b"avcC");
                ensure!(t.track.extradata.len() > 6, "mp4: avcC too short");
                b.0.extend_from_slice(&t.track.extradata); // ff_isom_write_avcc copies avcC as is
                b.end(pa);
                if self.flavor == Mp4Flavor::Ipod {
                    // mov_write_uuid_tag_ipod
                    b.u32(28);
                    b.fourcc(b"uuid");
                    for v in [0x6b68_40f2u32, 0x5f24_4fc5, 0xba39_a51b, 0xcf03_23f3, 0] {
                        b.u32(v);
                    }
                }
            }
            Codec::Hevc => {
                let ph = b.start(b"hvcC");
                let rec = write_hvcc(&t.track.extradata, &t.tag == b"hvc1")?;
                b.0.extend_from_slice(&rec);
                b.end(ph);
            }
            Codec::Av1 => {
                let pa = b.start(b"av1C");
                b.0.extend_from_slice(&crate::mux::mkv::write_av1c(&t.track.extradata).context("mp4: AV1 needs its configuration")?);
                b.end(pa);
            }
            Codec::Vp9 => {
                let pv = b.start(b"vpcC");
                b.0.extend_from_slice(&t.opts.vpcc);
                b.end(pv);
            }
            _ => unreachable!(),
        }
        if t.track.codec != Codec::H264
            && let Some(fo) = t.opts.field_order
        {
            // mov_write_fiel_tag
            let (a, c) = match fo {
                FieldOrder::Progressive => (1u8, 0u8),
                FieldOrder::Tt => (2, 1),
                FieldOrder::Bb => (2, 6),
                FieldOrder::Tb => (2, 9),
                FieldOrder::Bt => (2, 14),
            };
            let pf = b.start(b"fiel");
            b.u8(a);
            b.u8(c);
            b.end(pf);
        }
        if let Some(c) = t.opts.color
            && self.flavor == Mp4Flavor::Mp4
            && c.primaries != 2
            && c.transfer != 2
            && c.matrix != 2
        {
            let pc = b.start(b"colr");
            b.fourcc(b"nclx");
            b.u16(c.primaries);
            b.u16(c.transfer);
            b.u16(c.matrix);
            b.u8(if c.full_range { 0x80 } else { 0 });
            b.end(pc);
        }
        if let Some(sar) = t.opts.sample_aspect_ratio
            && sar.num != 0
            && sar.den != 0
        {
            let (n, d) = reduce(sar.num, sar.den, i32::MAX as i64);
            let pp = b.start(b"pasp");
            b.u32(n as u32);
            b.u32(d as u32);
            b.end(pp);
        }
        if self.flavor == Mp4Flavor::Mp4 {
            btrt(b, t); // write_btrt defaults to MODE_MP4 only
        }
        b.end(p);
        Ok(())
    }

    /// `mov_write_audio_tag` (MP4 mode, version 0).
    fn audio_entry(&self, b: &mut Buf, t: &MovTrack) -> Result<()> {
        let p = b.start(&t.tag);
        b.zeros(6);
        b.u16(1);
        b.u16(0); // version
        b.u16(0); // revision
        b.u32(0);
        b.u16(t.channels());
        b.u16(16);
        b.u16(0);
        b.u16(0); // packet size
        let mut sr = t.sample_rate();
        while sr > u16::MAX as u32 {
            sr >>= 1;
        }
        b.u16(if t.track.codec == Codec::Opus { 48000 } else { sr as u16 });
        b.u16(0);
        match t.track.codec {
            Codec::Aac | Codec::Mp3 => esds(b, t),
            Codec::Opus => dops(b, t)?,
            _ => unreachable!(),
        }
        if self.flavor == Mp4Flavor::Mp4 {
            btrt(b, t);
        }
        b.end(p);
        Ok(())
    }

    /// `mov_write_udta_tag`: meta (hdlr mdir/appl, ilst with ©too).
    fn udta(&self, b: &mut Buf) {
        if self.flavor == Mp4Flavor::ThreeGp {
            return; // 3GP user data holds only the 3GPP tags (none here): no udta
        }
        let p = b.start(b"udta");
        let pm = b.start_full(b"meta", 0, 0);
        b.u32(33);
        b.fourcc(b"hdlr");
        b.u32(0);
        b.u32(0);
        b.fourcc(b"mdir");
        b.fourcc(b"appl");
        b.u32(0);
        b.u32(0);
        b.u8(0);
        let pi = b.start(b"ilst");
        if let Some(tool) = self.options.encoding_tool.as_deref().filter(|s| !s.is_empty()) {
            let pt = b.start(b"\xa9too");
            b.u32(16 + tool.len() as u32);
            b.fourcc(b"data");
            b.u32(1);
            b.u32(0);
            b.0.extend_from_slice(tool.as_bytes());
            b.end(pt);
        }
        b.end(pi);
        b.end(pm);
        b.end(p);
    }
}

/// `mov_write_hdlr_tag` for a track in MP4 mode.
fn hdlr(b: &mut Buf, t: &MovTrack) {
    let (ty, default) = if t.is_video() { (b"vide", "VideoHandler") } else { (b"soun", "SoundHandler") };
    let name = if t.opts.handler_name.is_empty() { default } else { &t.opts.handler_name };
    let p = b.start_full(b"hdlr", 0, 0);
    b.u32(0); // handler (pre_defined)
    b.fourcc(ty);
    b.zeros(12);
    b.0.extend_from_slice(name.as_bytes());
    b.u8(0);
    b.end(p);
}

/// `mov_write_btrt_tag`.
fn btrt(b: &mut Buf, t: &MovTrack) {
    let (buffer, max, avg) = t.bit_rates();
    if max == 0 && avg == 0 && buffer == 0 {
        return;
    }
    let p = b.start(b"btrt");
    b.u32(buffer);
    b.u32(max);
    b.u32(avg);
    b.end(p);
}

/// `put_descr`.
fn put_descr(b: &mut Buf, tag: u8, size: u32) {
    b.u8(tag);
    for i in (1..=3).rev() {
        b.u8(((size >> (7 * i)) | 0x80) as u8);
    }
    b.u8((size & 0x7f) as u8);
}

/// `mov_write_esds_tag` for audio.
fn esds(b: &mut Buf, t: &MovTrack) {
    let (buffer, max, avg) = t.bit_rates();
    let dsi = t.track.codec == Codec::Aac && !t.track.extradata.is_empty();
    let dsi_len = if dsi { 5 + t.track.extradata.len() as u32 } else { 0 };
    let p = b.start_full(b"esds", 0, 0);
    put_descr(b, 0x03, 3 + 5 + 13 + dsi_len + 5 + 1);
    b.u16(t.track_id as u16);
    b.u8(0);
    put_descr(b, 0x04, 13 + dsi_len);
    let oti = match t.track.codec {
        Codec::Mp3 if t.sample_rate() > 24000 => 0x6B,
        Codec::Mp3 => 0x69,
        _ => 0x40,
    };
    b.u8(oti);
    b.u8(0x15); // audio stream
    b.u24(buffer);
    b.u32(max);
    b.u32(avg);
    if dsi {
        put_descr(b, 0x05, t.track.extradata.len() as u32);
        b.0.extend_from_slice(&t.track.extradata);
    }
    put_descr(b, 0x06, 1);
    b.u8(0x02);
    b.end(p);
}

/// `mov_write_dops_tag`: OpusHead to OpusSpecificBox.
fn dops(b: &mut Buf, t: &MovTrack) -> Result<()> {
    let x = &t.track.extradata;
    ensure!(x.len() >= 19, "invalid extradata size");
    let channels = x[9];
    let map = x[18];
    let p = b.start(b"dOps");
    b.u8(0);
    b.u8(channels);
    b.u16(u16::from_le_bytes([x[10], x[11]]));
    b.u32(u32::from_le_bytes([x[12], x[13], x[14], x[15]]));
    b.u16(u16::from_le_bytes([x[16], x[17]]));
    b.u8(map);
    if map != 0 {
        ensure!(x.len() >= 21 + channels as usize, "invalid extradata size");
        b.0.extend_from_slice(&x[19..21 + channels as usize]);
    }
    b.end(p);
    Ok(())
}

/// `mov_preroll_write_stbl_atoms`: sgpd / sbgp "roll" for AAC and Opus.
fn preroll_atoms(b: &mut Buf, t: &MovTrack) -> Result<()> {
    if t.entries.is_empty() {
        return Ok(());
    }
    // (count, roll_distance, group_description_index)
    let mut groups: Vec<(u32, i16, u32)> = Vec::new();
    let mut group = 0u32;
    if t.track.codec == Codec::Opus {
        let roll_samples = rescale_q(80, Rational::new(1, 1000), Rational::new(1, 48000));
        for i in 0..t.entries.len() {
            let mut remaining = roll_samples;
            let mut distance = 0i64;
            for j in (0..i).rev() {
                remaining -= t.cluster_duration(j);
                distance += 1;
                if remaining <= 0 {
                    break;
                }
            }
            if remaining > 0 {
                distance = 0;
            }
            ensure!(distance <= 32, "mp4: Opus roll distance {distance} > 32 packets");
            match groups.last_mut() {
                Some(g) if i > 0 && g.1 as i64 == distance => g.0 += 1,
                _ => {
                    let idx = if distance != 0 {
                        group += 1;
                        group
                    } else {
                        0
                    };
                    groups.push((1, distance as i16, idx));
                }
            }
        }
    } else {
        group += 1;
        groups.push((t.sample_count, 1, group));
    }
    if group == 0 {
        return Ok(());
    }
    let p = b.start_full(b"sgpd", 1, 0);
    b.fourcc(b"roll");
    b.u32(2);
    b.u32(group);
    for g in &groups {
        if g.2 != 0 {
            b.u16((-g.1) as u16);
        }
    }
    b.end(p);
    let p = b.start_full(b"sbgp", 0, 0);
    b.fourcc(b"roll");
    b.u32(groups.len() as u32);
    for g in &groups {
        b.u32(g.0);
        b.u32(g.2);
    }
    b.end(p);
    Ok(())
}

/// `build_chunks`: consecutive samples of one track that are contiguous in the file go in one
/// chunk while it stays under 1 MiB.
fn build_chunks(t: &mut MovTrack) {
    if t.entries.is_empty() {
        return;
    }
    t.entries[0].chunk_num = 1;
    if t.chunk_count != 0 {
        return;
    }
    t.chunk_count = 1;
    let mut chunk = 0usize;
    let mut chunk_size = t.entries[0].size as u64;
    for i in 1..t.entries.len() {
        let (cpos, cnum) = (t.entries[chunk].pos, t.entries[chunk].chunk_num);
        if cpos + chunk_size == t.entries[i].pos && chunk_size + (t.entries[i].size as u64) < (1 << 20) {
            chunk_size += t.entries[i].size as u64;
            t.entries[chunk].samples_in_chunk += 1;
        } else {
            t.entries[i].chunk_num = cnum + 1;
            chunk = i;
            chunk_size = t.entries[i].size as u64;
            t.chunk_count += 1;
        }
    }
}

/// `ff_format_shift_data`: moves `[from, end)` forward by `shift` bytes.
fn shift_data<W: Read + Write + Seek>(out: &mut W, from: u64, end: u64, shift: u64) -> Result<()> {
    const BUF: u64 = 1 << 20;
    let mut buf = vec![0u8; BUF as usize];
    let mut pos = end;
    while pos > from {
        let n = BUF.min(pos - from);
        pos -= n;
        out.seek(SeekFrom::Start(pos))?;
        out.read_exact(&mut buf[..n as usize]).context("mp4: reading back for faststart")?;
        out.seek(SeekFrom::Start(pos + shift))?;
        out.write_all(&buf[..n as usize])?;
    }
    Ok(())
}

/// mux.c's `guess_pkt_duration` for a packet without a duration, in the track's time base.
fn guess_duration(t: &Track, data: &[u8]) -> i64 {
    match t.kind {
        TrackKind::Video { frame_rate: Some(fr), .. } if fr.num > 0 && fr.den > 0 => rescale_q(1, fr.inv(), t.time_base),
        TrackKind::Video { .. } => {
            if t.time_base.num * 1000 > t.time_base.den {
                1
            } else {
                0
            }
        }
        TrackKind::Audio { sample_rate, .. } if sample_rate > 0 => {
            let frame = match t.codec {
                Codec::Aac => {
                    // frameLengthFlag of the GASpecificConfig: 960 instead of 1024
                    if aac_frame_length_short(&t.extradata) { 960 } else { 1024 }
                }
                Codec::Mp3 => 1152,
                Codec::Opus => opus_packet_samples(data),
                _ => 0,
            };
            if frame == 0 { 0 } else { rescale_q(frame, Rational::new(1, sample_rate as i64), t.time_base) }
        }
        _ => 0,
    }
}

/// Whether an AudioSpecificConfig sets frameLengthFlag (960-sample frames).
fn aac_frame_length_short(asc: &[u8]) -> bool {
    let mut r = BitReader::new(asc);
    let mut ot = r.bits(5);
    if ot == 31 {
        ot = 32 + r.bits(6);
    }
    if r.bits(4) == 15 {
        r.bits(24);
    }
    r.bits(4);
    if ot == 5 || ot == 29 {
        if r.bits(4) == 15 {
            r.bits(24);
        }
        ot = r.bits(5);
        if ot == 31 {
            ot = 32 + r.bits(6);
        }
    }
    matches!(ot, 1 | 2 | 3 | 4 | 17) && r.bits(1) == 1
}

/// Samples (at 48 kHz) in an Opus packet, from its TOC (RFC 6716 3.1).
fn opus_packet_samples(p: &[u8]) -> i64 {
    let Some(&toc) = p.first() else { return 0 };
    let config = toc >> 3;
    let frame: i64 = match config {
        0..=11 => [480, 960, 1920, 2880][(config & 3) as usize],
        12..=15 => [480, 960][(config & 1) as usize],
        _ => [120, 240, 480, 960][(config & 3) as usize],
    };
    let frames = match toc & 3 {
        0 => 1,
        1 | 2 => 2,
        _ => p.get(1).map(|b| (b & 0x3f) as i64).unwrap_or(0),
    };
    frame * frames
}

/// MSB-first bit reader that returns zeros past the end.
pub(crate) struct BitReader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> BitReader<'a> {
    pub(crate) fn new(data: &'a [u8]) -> Self {
        BitReader { data, pos: 0 }
    }

    pub(crate) fn bits(&mut self, n: u32) -> u32 {
        let mut v = 0u32;
        for _ in 0..n {
            let byte = self.data.get(self.pos / 8).copied().unwrap_or(0);
            v = (v << 1) | ((byte >> (7 - self.pos % 8)) & 1) as u32;
            self.pos += 1;
        }
        v
    }

    pub(crate) fn left(&self) -> isize {
        self.data.len() as isize * 8 - self.pos as isize
    }
}

/// `ff_isom_write_hvcc` for input that already is an hvcC record (`write_configuration_record`
/// with FLAG_IS_NALFF): re-writes the header with FFmpeg's normalisations and keeps only the
/// VPS, SPS, PPS and SEI arrays of the base layer, in that order.
pub fn write_hvcc(data: &[u8], ps_array_completeness: bool) -> Result<Vec<u8>> {
    ensure!(data.len() >= 23 && data[0] == 1, "mp4: invalid hvcC record");
    let mut r = BitReader::new(data);
    r.bits(8);
    let profile_space = r.bits(2);
    let tier = r.bits(1);
    let profile_idc = r.bits(5);
    let compat = r.bits(32);
    let constraint = ((r.bits(32) as u64) << 16) | r.bits(16) as u64;
    let level = r.bits(8);
    r.bits(4);
    let mut min_spatial = r.bits(12);
    r.bits(6);
    let mut parallelism = r.bits(2);
    r.bits(6);
    let chroma = r.bits(2);
    r.bits(5);
    let luma = r.bits(3);
    r.bits(5);
    let chroma_depth = r.bits(3);
    r.bits(16); // avgFrameRate
    r.bits(2); // constantFrameRate
    let temporal_layers = r.bits(3);
    let temporal_nested = r.bits(1);
    let length_size = r.bits(2);
    let num_arrays = r.bits(8);
    // arrays by index: VPS, SPS, PPS, SEI prefix, SEI suffix
    const TYPES: [u32; 5] = [32, 33, 34, 39, 40];
    let mut arrays: [Vec<&[u8]>; 5] = Default::default();
    let mut array_type = [0u32; 5];
    for _ in 0..num_arrays {
        r.bits(2);
        let ty = r.bits(6);
        let n = r.bits(16);
        for _ in 0..n {
            let len = r.bits(16) as usize;
            ensure!(len as isize <= r.left() / 8, "mp4: truncated hvcC");
            let start = r.pos / 8;
            let nal = &data[start..start + len];
            r.pos += len * 8;
            if let Some(idx) = TYPES.iter().position(|&x| x == ty) {
                ensure!(nal.len() >= 2, "mp4: bad NAL in hvcC");
                let nal_type = (nal[0] >> 1) as u32 & 0x3f;
                let layer = (((nal[0] & 1) << 5) | (nal[1] >> 3)) as u32;
                if layer > 0 {
                    continue;
                }
                if arrays[idx].is_empty() {
                    array_type[idx] = nal_type;
                }
                arrays[idx].push(nal);
            }
        }
    }
    if min_spatial > 4095 {
        min_spatial = 0;
    }
    if min_spatial == 0 {
        parallelism = 0;
    }
    if ps_array_completeness {
        ensure!(!arrays[0].is_empty() && arrays[0].len() <= 16, "mp4: hvcC needs 1 to 16 VPS");
        ensure!(!arrays[1].is_empty() && arrays[1].len() <= 16 && !arrays[2].is_empty() && arrays[2].len() <= 64, "mp4: hvcC needs SPS and PPS");
    }
    let mut b = Buf::default();
    b.u8(1);
    b.u8((profile_space << 6 | tier << 5 | profile_idc) as u8);
    b.u32(compat);
    b.u32((constraint >> 16) as u32);
    b.u16(constraint as u16);
    b.u8(level as u8);
    b.u16((min_spatial | 0xf000) as u16);
    b.u8((parallelism | 0xfc) as u8);
    b.u8((chroma | 0xfc) as u8);
    b.u8((luma | 0xf8) as u8);
    b.u8((chroma_depth | 0xf8) as u8);
    b.u16(0); // avgFrameRate
    b.u8((temporal_layers << 3 | temporal_nested << 2 | length_size) as u8);
    b.u8(arrays.iter().filter(|a| !a.is_empty()).count() as u8);
    for (i, a) in arrays.iter().enumerate() {
        if a.is_empty() {
            continue;
        }
        let complete = ps_array_completeness && matches!(array_type[i], 32..=34);
        b.u8(((complete as u32) << 7 | (array_type[i] & 0x3f)) as u8);
        b.u16(a.len() as u16);
        for nal in a {
            b.u16(nal.len() as u16);
            b.0.extend_from_slice(nal);
        }
    }
    Ok(b.0)
}

/// `ff_mov_iso639_to_lang` (MP4 packing; "und" for codes it can't pack).
fn iso639_to_lang(code: &str) -> u16 {
    let c = code.as_bytes();
    if c.len() == 3 && c.iter().all(|b| b.is_ascii_lowercase()) {
        let mut v = 0u16;
        for &b in c {
            v = (v << 5) | (b - 0x60) as u16;
        }
        v
    } else {
        0x55c4 // "und"
    }
}

fn gcd(a: i64, b: i64) -> i64 {
    let (mut a, mut b) = (a.abs(), b.abs());
    while b != 0 {
        (a, b) = (b, a % b);
    }
    a
}

/// `av_gcd_q`; None when the lcm of the denominators reaches `max_den`.
fn gcd_q(a: Rational, b: Rational, max_den: i64) -> Option<Rational> {
    let g = gcd(a.den, b.den);
    let lcm = (a.den / g) as i128 * b.den as i128;
    if lcm < max_den as i128 { Some(Rational::new(gcd(a.num, b.num), lcm as i64)) } else { None }
}

/// `av_reduce` (exact cases).
fn reduce(num: i64, den: i64, max: i64) -> (i64, i64) {
    let g = gcd(num, den).max(1);
    let (n, d) = (num / g, den / g);
    if n.abs() <= max && d <= max {
        (n, d)
    } else {
        // closest fraction within range, as av_reduce would find; rare for aspect ratios
        let scale = (n.abs().max(d) + max - 1) / max;
        (n / scale, (d / scale).max(1))
    }
}

/// `av_compare_ts`, exactly.
fn compare_ts(a: i64, tb_a: Rational, b: i64, tb_b: Rational) -> i32 {
    let l = a as i128 * tb_a.num as i128 * tb_b.den as i128;
    let r = b as i128 * tb_b.num as i128 * tb_a.den as i128;
    (l > r) as i32 - (l < r) as i32
}

/// Big-endian box builder.
#[derive(Default)]
struct Buf(Vec<u8>);

impl Buf {
    fn u8(&mut self, v: u8) {
        self.0.push(v);
    }
    fn u16(&mut self, v: u16) {
        self.0.extend_from_slice(&v.to_be_bytes());
    }
    fn u24(&mut self, v: u32) {
        self.0.extend_from_slice(&v.to_be_bytes()[1..]);
    }
    fn u32(&mut self, v: u32) {
        self.0.extend_from_slice(&v.to_be_bytes());
    }
    fn u64(&mut self, v: u64) {
        self.0.extend_from_slice(&v.to_be_bytes());
    }
    fn fourcc(&mut self, f: &[u8; 4]) {
        self.0.extend_from_slice(f);
    }
    fn zeros(&mut self, n: usize) {
        self.0.resize(self.0.len() + n, 0);
    }
    /// 32 or 64 bits by box version.
    fn var(&mut self, version: u8, v: u64) {
        if version == 1 { self.u64(v) } else { self.u32(v as u32) }
    }
    fn time(&mut self, version: u8, v: u64) {
        self.var(version, v)
    }
    fn start(&mut self, f: &[u8; 4]) -> usize {
        let p = self.0.len();
        self.u32(0);
        self.fourcc(f);
        p
    }
    fn start_full(&mut self, f: &[u8; 4], version: u8, flags: u32) -> usize {
        let p = self.start(f);
        self.u8(version);
        self.u24(flags);
        p
    }
    fn end(&mut self, p: usize) {
        let size = (self.0.len() - p) as u32;
        self.0[p..p + 4].copy_from_slice(&size.to_be_bytes());
    }
}

#[cfg(test)]
mod tests {
    //! Writer checks; the reader and ffmpeg helpers live in demux::mp4's tests.

    use super::*;
    use crate::demux::mp4::Mp4Reader;
    use crate::demux::mp4::tests::{box_diff, errors, ffmpeg, h264, make_input, p, remux, run};
    use std::collections::BTreeMap;
    use std::io::Cursor;

    fn top_level(d: &[u8]) -> Vec<String> {
        let mut v = Vec::new();
        let mut pos = 0usize;
        while pos + 8 <= d.len() {
            let mut size = u32::from_be_bytes(d[pos..pos + 4].try_into().unwrap()) as u64;
            if size == 1 {
                size = u64::from_be_bytes(d[pos + 8..pos + 16].try_into().unwrap());
            }
            v.push(String::from_utf8_lossy(&d[pos + 4..pos + 8]).into_owned());
            if size < 8 {
                break;
            }
            pos += size as usize;
        }
        v
    }

    #[test]
    fn mp4_mux_opus_and_mp3_match_ffmpeg() {
        let Some(ff) = ffmpeg() else { return };
        let dir = tempfile::tempdir().unwrap();
        let x264 = ["-c:v", "libx264", "-preset", "veryfast", "-bf", "2", "-g", "30", "-pix_fmt", "yuv420p"];
        let mut report = Vec::new();
        for (name, audio) in [("opus.mp4", ["-c:a", "libopus", "-b:a", "64k"]), ("mp3.mp4", ["-c:a", "libmp3lame", "-b:a", "128k"])] {
            let input = dir.path().join(name);
            let mut args = vec!["-f", "lavfi", "-i", "testsrc=size=320x240:rate=30:duration=2", "-f", "lavfi", "-i", "sine=frequency=440:sample_rate=48000:duration=2"];
            args.extend_from_slice(&x264);
            args.extend_from_slice(&audio);
            args.push(p(&input));
            run(&ff, &args);
            for faststart in [false, true] {
                let ours = dir.path().join(format!("ours-{faststart}-{name}"));
                let theirs = dir.path().join(format!("ffmpeg-{faststart}-{name}"));
                remux(&input, &ours, faststart).unwrap();
                let mut args = vec!["-i", p(&input), "-map", "0", "-c", "copy"];
                if faststart {
                    args.extend_from_slice(&["-movflags", "+faststart"]);
                }
                args.push(p(&theirs));
                run(&ff, &args);
                assert_eq!(errors(&ff, &["-i", p(&ours), "-f", "null", "-"]), "", "{name}: ffmpeg complains about our file");
                let diffs = box_diff(&std::fs::read(&ours).unwrap(), &std::fs::read(&theirs).unwrap());
                if !diffs.is_empty() {
                    report.push(format!("{name} (faststart {faststart}):\n  {}", diffs.join("\n  ")));
                }
            }
        }
        assert!(report.is_empty(), "files differ from ffmpeg -c copy:\n{}", report.join("\n"));
    }

    #[test]
    fn mp4_mux_layouts() {
        let Some(ff) = ffmpeg() else { return };
        let dir = tempfile::tempdir().unwrap();
        let input = dir.path().join("in.mp4");
        h264(&ff, &input, &[]);
        for (faststart, order) in [(false, ["ftyp", "free", "mdat", "moov"]), (true, ["ftyp", "moov", "free", "mdat"])] {
            let out = dir.path().join(format!("out-{faststart}.mp4"));
            remux(&input, &out, faststart).unwrap();
            assert_eq!(top_level(&std::fs::read(&out).unwrap()), order, "faststart {faststart}");
            // the decoded frames are those of the input
            let md5 = |f: &Path| run(&ff, &["-v", "error", "-i", p(f), "-map", "0", "-f", "framemd5", "-"]);
            assert_eq!(md5(&out), md5(&input));
        }
    }

    #[test]
    fn mp4_mux_from_scratch() {
        // Packets made up here (not from a demuxer), with the default options.
        let Some(ff) = ffmpeg() else { return };
        let dir = tempfile::tempdir().unwrap();
        let input = dir.path().join("in.mp4");
        make_input(&ff, &input, &["-c:v", "libx264", "-preset", "veryfast", "-bf", "0", "-g", "15", "-pix_fmt", "yuv420p"], &["-an"]);
        let mut r = Mp4Reader::open(&input).unwrap();
        let mut track = r.tracks()[0].clone();
        track.time_base = Rational::new(1, 1000); // a different time base than the file's
        let out = dir.path().join("out.mp4");
        let mut w = Mp4Writer::create(&out, &[track], Mp4Options::default()).unwrap();
        let mut n = 0i64;
        while let Some(pk) = r.next_packet().unwrap() {
            let ts = n * 1000 / 30;
            w.write_packet(Packet { pts: ts, dts: ts, duration: 0, ..pk }).unwrap();
            n += 1;
        }
        w.finish().unwrap();
        assert_eq!(errors(&ff, &["-i", p(&out), "-f", "null", "-"]), "");
        let info = errors(&ff, &["-v", "info", "-i", p(&out)]);
        assert!(info.contains("Duration: 00:00:02.00"), "{info}");
        assert!(info.contains("encoder         : Captare"), "{info}");
    }

    #[test]
    fn mp4_mux_rejects_bad_input() {
        let video = Track { codec: Codec::H264, kind: TrackKind::Video { width: 64, height: 64, frame_rate: None }, time_base: Rational::new(1, 30), extradata: vec![1, 0x64, 0, 0x1f, 0xff, 0xe0, 0], duration: None, codec_tag: String::new() };
        let audio = Track { codec: Codec::Aac, kind: TrackKind::Audio { sample_rate: 48000, channels: 2 }, time_base: Rational::new(1, 48000), extradata: vec![0x11, 0x90], duration: None, codec_tag: String::new() };
        let new = |tracks: &[Track]| Mp4Writer::new(Cursor::new(Vec::new()), tracks, Mp4Options::default());
        assert!(new(&[Track { codec: Codec::Vp9, ..video.clone() }]).is_err());
        assert!(new(&[Track { extradata: vec![0, 0, 0, 1, 0x67], ..video.clone() }]).is_err(), "Annex B extradata");
        assert!(new(&[Track { kind: TrackKind::Other, ..video.clone() }]).is_err());
        let pk = |track, pts, dts, data: &[u8]| Packet { track, pts, dts, duration: 1, keyframe: true, data: data.to_vec() };
        let mut w = new(std::slice::from_ref(&video)).unwrap();
        w.write_packet(pk(0, 1, 1, b"abc")).unwrap();
        assert!(w.write_packet(pk(0, 1, 1, b"abc")).is_err(), "same dts twice");
        assert!(w.write_packet(pk(0, 1, 2, b"abc")).is_err(), "pts < dts");
        assert!(w.write_packet(pk(5, 3, 3, b"abc")).is_err(), "no such track");
        let mut w = new(std::slice::from_ref(&audio)).unwrap();
        assert!(w.write_packet(pk(0, 0, 0, &[0xff, 0xf1, 0x50, 0x80, 0, 0x1f, 0xfc])).and_then(|_| w.finish().map(|_| ())).is_err(), "ADTS");
        // an empty file is still valid (movenc leaves out tracks without samples)
        let w = new(&[video, audio]).unwrap();
        let out = w.finish().unwrap().into_inner();
        assert_eq!(top_level(&out), ["ftyp", "free", "mdat", "moov"]);
        let r = Mp4Reader::new(Cursor::new(out)).unwrap();
        assert_eq!(r.tracks().len(), 0);
    }

    /// A file that keeps only small writes (headers), reading zeros elsewhere: lets a test
    /// write more than 4 GiB without the disk space.
    #[derive(Default)]
    struct Sparse {
        pos: u64,
        len: u64,
        kept: BTreeMap<u64, Vec<u8>>,
    }

    impl Write for Sparse {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            if buf.len() < 512 * 1024 {
                // drop what this write covers of earlier small writes, then keep it
                let end = self.pos + buf.len() as u64;
                let starts: Vec<u64> = self.kept.range(..end).map(|(&k, _)| k).collect();
                for k in starts {
                    let v = &self.kept[&k];
                    if k + v.len() as u64 > self.pos {
                        let v = self.kept.remove(&k).unwrap();
                        if k < self.pos {
                            self.kept.insert(k, v[..(self.pos - k) as usize].to_vec());
                        }
                        if k + v.len() as u64 > end {
                            self.kept.insert(end, v[(end - k) as usize..].to_vec());
                        }
                    }
                }
                self.kept.insert(self.pos, buf.to_vec());
            }
            self.pos += buf.len() as u64;
            self.len = self.len.max(self.pos);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl Read for Sparse {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            let n = buf.len().min(self.len.saturating_sub(self.pos) as usize);
            let buf = &mut buf[..n];
            buf.fill(0);
            let end = self.pos + n as u64;
            for (&k, v) in self.kept.range(..end) {
                let (s, e) = (k.max(self.pos), (k + v.len() as u64).min(end));
                if s < e {
                    buf[(s - self.pos) as usize..(e - self.pos) as usize].copy_from_slice(&v[(s - k) as usize..(e - k) as usize]);
                }
            }
            self.pos = end;
            Ok(n)
        }
    }

    impl Seek for Sparse {
        fn seek(&mut self, to: SeekFrom) -> std::io::Result<u64> {
            self.pos = match to {
                SeekFrom::Start(p) => p,
                SeekFrom::End(d) => (self.len as i64 + d) as u64,
                SeekFrom::Current(d) => (self.pos as i64 + d) as u64,
            };
            Ok(self.pos)
        }
    }

    #[test]
    fn mp4_mux_over_4gib_uses_co64_and_64bit_mdat() {
        let track = Track { codec: Codec::H264, kind: TrackKind::Video { width: 64, height: 64, frame_rate: Some(Rational::new(30, 1)) }, time_base: Rational::new(1, 30), extradata: vec![1, 0x64, 0, 0x1f, 0xff, 0xe0, 0], duration: None, codec_tag: String::new() };
        let frame = 1 << 20;
        let count = 4200i64; // 4.1 GiB
        for faststart in [false, true] {
            let mut w = Mp4Writer::new(Sparse::default(), std::slice::from_ref(&track), Mp4Options { faststart, ..Default::default() }).unwrap();
            for i in 0..count {
                w.write_packet(Packet { track: 0, pts: i, dts: i, duration: 1, keyframe: i % 30 == 0, data: vec![0; frame] }).unwrap();
            }
            let mut f = w.finish().unwrap();
            let mut head = vec![0u8; 64];
            f.seek(SeekFrom::Start(0)).unwrap();
            f.read_exact(&mut head).unwrap();
            let moov_at = if faststart {
                // ftyp, then moov, then the 64-bit mdat
                let ftyp = u32::from_be_bytes(head[0..4].try_into().unwrap()) as u64;
                assert_eq!(&head[ftyp as usize + 4..ftyp as usize + 8], b"moov");
                ftyp
            } else {
                // the free box became the 64-bit mdat header
                assert_eq!(&head[32..48], &[&[0, 0, 0, 1][..], b"mdat", &(count as u64 * frame as u64 + 16).to_be_bytes()].concat()[..]);
                32 + count as u64 * frame as u64 + 16
            };
            let mut moov = vec![0u8; 8];
            f.seek(SeekFrom::Start(moov_at)).unwrap();
            f.read_exact(&mut moov).unwrap();
            assert_eq!(&moov[4..8], b"moov");
            let mut body = vec![0u8; u32::from_be_bytes(moov[0..4].try_into().unwrap()) as usize - 8];
            f.read_exact(&mut body).unwrap();
            assert!(body.windows(4).any(|w| w == b"co64"), "faststart {faststart}: no co64");
            assert!(!body.windows(4).any(|w| w == b"stco"), "faststart {faststart}: stco");
            if faststart {
                // the free box became the mdat's 64-bit size, so the mdat follows moov directly
                f.seek(SeekFrom::Start(moov_at + 8 + body.len() as u64)).unwrap();
                let mut h = vec![0u8; 16];
                f.read_exact(&mut h).unwrap();
                assert_eq!(&h[..], &[&[0, 0, 0, 1][..], b"mdat", &(count as u64 * frame as u64 + 16).to_be_bytes()].concat()[..]);
            }
            // the reader finds every sample where the writer put it
            let mut r = Mp4Reader::new(f).unwrap();
            assert_eq!(r.duration(), Some(140.0));
            assert_eq!(r.tracks()[0].time_base, Rational::new(1, 15360));
            let mut n = 0;
            while let Some(pk) = r.next_packet().unwrap() {
                assert_eq!((pk.dts, pk.data.len(), pk.keyframe), (n * 512, frame, n % 30 == 0));
                n += 1;
            }
            assert_eq!(n, count);
        }
    }
}
