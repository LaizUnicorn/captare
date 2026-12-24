//! MP4 / MOV demuxer: mp4, m4v, m4a, mov (with or without ftyp), 3gp and 3g2 files, plain or
//! fragmented.
//!
//! Follows FFmpeg's libavformat/mov.c (the box readers for moov, trak, mdhd, hdlr, stsd and
//! its sample entries, stts, ctts, stss, stsc, stsz / stz2, stco / co64, elst, esds, dOps,
//! dfLa, moof / traf / tfhd / tfdt / trun; `mov_build_index`, `mov_fix_index` (the advanced
//! edit list), `mov_update_sample_durations`, `mov_find_next_sample`, `mov_finalize_packet`, `mov_seek_stream` /
//! `mov_read_seek` with seek_streams_individually), libavformat/isom.c
//! (`ff_mp4_read_dec_config_descr`), libavformat/seek.c (`ff_index_search_timestamp`),
//! libavformat/demux.c (`update_stream_timings`, for the duration) and libavcodec/mpeg4audio.c
//! (the AudioSpecificConfig fields the demuxer uses).
//!
//! Rust port of FFmpeg (LGPL-2.1-or-later), see NOTICE.
//!
//! Not ported: external data references, compressed moov (cmov), encryption, more than one
//! sample description per track (the first is used), mfra / sidx fragment seeking, metadata
//! other than what Captare reads. Packets FFmpeg flags as "discard" (outside the edit list)
//! are returned like the others, as ffmpeg's demuxer returns them.

use std::fs::File;
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::path::Path;

use anyhow::{Context, Result, anyhow, bail, ensure};

use crate::mux::mp4::{BitReader, ColorInfo, FieldOrder, Mp4TrackOptions, PacketExtra};
use crate::types::{Codec, Packet, Rational, Track, TrackKind, rescale};

const AV_TIME_BASE: i64 = 1_000_000;
/// mov.c's default `max_stts_delta`.
const MAX_STTS_DELTA: u32 = u32::MAX - 48000 * 10;
/// Largest moov / moof read into memory.
const MAX_HEADER_BOX: u64 = 1 << 30;

/// One sample of the index (FFmpeg's `AVIndexEntry`) with its time-to-sample entry.
#[derive(Debug, Clone, Copy)]
struct Sample {
    pos: u64,
    size: u32,
    /// The dts (`timestamp`).
    ts: i64,
    keyframe: bool,
    discard: bool,
    /// Which of the edit list's parts it is in, from 0.
    part: u32,
    /// (composition offset, duration), when the track's time-to-sample data covers it.
    tts: Option<(i64, i64)>,
}

/// Sample-entry details (`mov_parse_stsd_*` and the boxes inside the entry).
#[derive(Debug, Clone, Default)]
struct Stsd {
    format: [u8; 4],
    width: u32,
    height: u32,
    channels: u32,
    sample_rate: u32,
    bits_per_coded_sample: u32,
    samples_per_frame: u32,
    bytes_per_frame: u32,
    extradata: Vec<u8>,
    /// esds object type indication.
    oti: Option<u8>,
    esds_bit_rate: u64,
    compressor: String,
    pasp: Option<(u32, u32)>,
    colr: Option<ColorInfo>,
    fiel: Option<FieldOrder>,
    lpcm_flags: Option<u32>,
    /// The box pcmC of `ipcm` and `fpcm`, and whether the box enda says little endian.
    pcmc: Vec<u8>,
    little: bool,
    /// The vpcC box's contents.
    vpcc: Vec<u8>,
}

/// Per-track parse state (FFmpeg's `MOVStreamContext`).
#[derive(Debug, Default)]
struct Trak {
    track_id: u32,
    handler: [u8; 4],
    handler_name: String,
    time_scale: i64,
    /// `st->duration`.
    duration: i64,
    language: String,
    stsd: Option<Stsd>,
    stsd_version: u8,
    stts: Vec<(u32, u32)>,
    ctts: Vec<(u32, i32)>,
    dts_shift: i64,
    keyframes: Vec<u32>,
    keyframe_absent: bool,
    stps: Vec<u32>,
    sdtp: Vec<u8>,
    stsc: Vec<(u32, u32, u32)>,
    /// `sc->sample_size` (from stsd for PCM, else stsz's).
    sample_size: u32,
    stsz_sample_size: u32,
    sample_sizes: Vec<u32>,
    sample_count: u32,
    chunk_offsets: Vec<u64>,
    /// (duration, media time); durations in the track time scale once indexed.
    elst: Vec<(i64, i64)>,
    nb_frames_for_fps: u64,
    duration_for_fps: i64,
    // after indexing
    index: Vec<Sample>,
    has_ctts: bool,
    has_stts: bool,
    min_corrected_pts: i64,
    time_offset: i64,
    start_time: Option<i64>,
    /// See [`Mp4Reader::edit_shift`]; set by `fix_index`.
    edit_shift: Option<i64>,
    /// See [`Mp4Reader::edited`]; set by `fix_index`.
    edited: Vec<Vec<(i64, i64)>>,
    /// The first decoding times as stored, without the edit list.
    stored_dts: Vec<i64>,
    bit_rate: u64,
    current: usize,
    /// `first_discard_sample` / `last_discard_sample` (0 = not set), in samples.
    first_discard: i64,
    last_discard: i64,
    // fragments
    trex: Trex,
    frag_end: Option<i64>,
    frag_samples: usize,
    /// The movie (mvhd) display matrix, set before the trak is read (`movie_display_matrix`).
    movie_matrix: [[i32; 3]; 3],
    /// tkhd's matrix combined with the movie's, when it is not the identity (mov_read_tkhd).
    display_matrix: Option<[i32; 9]>,
}

#[derive(Debug, Clone, Copy, Default)]
struct Trex {
    duration: u32,
    size: u32,
    flags: u32,
}

/// What `ftyp` says (mov.c's `isom` and the compatible brands check).
#[derive(Debug, Clone, Copy)]
struct Brands {
    isom: bool,
    qt_compatible: bool,
}

/// Cheap file information: tracks and duration, without reading media data.
#[derive(Debug, Clone, PartialEq)]
pub struct Mp4Info {
    pub tracks: Vec<Track>,
    /// Seconds, as ffmpeg reports it (from the streams' start times and durations).
    pub duration: Option<f64>,
    /// The ftyp major brand ("qt  " for QuickTime files without ftyp).
    pub major_brand: String,
}

/// Reads packets from an MP4 / MOV file.
pub struct Mp4Reader<R: Read + Seek> {
    r: R,
    file_size: u64,
    traks: Vec<Trak>,
    tracks: Vec<Track>,
    duration: Option<f64>,
    major_brand: String,
    encoding_tool: Option<String>,
    fragmented: bool,
    /// mvhd's creation time as FFmpeg's `creation_time` metadata, in seconds since 1970.
    creation_time: Option<u64>,
    /// See [`Mp4Reader::last_packet`].
    last: (u32, bool),
    opus_discard: u32,
}

/// Opens `path` and reads its headers only (tracks and duration).
pub fn probe(path: impl AsRef<Path>) -> Result<Mp4Info> {
    let r = Mp4Reader::open(path)?;
    Ok(Mp4Info { tracks: r.tracks.clone(), duration: r.duration, major_brand: r.major_brand.clone() })
}

impl Mp4Reader<BufReader<File>> {
    pub fn open(path: impl AsRef<Path>) -> Result<Mp4Reader<BufReader<File>>> {
        let path = path.as_ref();
        let f = File::open(path).with_context(|| format!("opening {}", path.display()))?;
        Mp4Reader::new(BufReader::with_capacity(1 << 16, f)).with_context(|| format!("reading {}", path.display()))
    }
}

impl<R: Read + Seek> Mp4Reader<R> {
    /// Reads the headers of an MP4 / MOV stream.
    pub fn new(mut r: R) -> Result<Mp4Reader<R>> {
        let file_size = r.seek(SeekFrom::End(0))?;
        let mut me = Mp4Reader { r, file_size, traks: Vec::new(), tracks: Vec::new(), duration: None, major_brand: String::new(), encoding_tool: None, fragmented: false, creation_time: None, last: (0, false), opus_discard: 0 };
        me.read_top_level()?;
        Ok(me)
    }

    pub fn tracks(&self) -> &[Track] {
        &self.tracks
    }

    /// Duration in seconds (ffmpeg's format duration), when known.
    pub fn duration(&self) -> Option<f64> {
        self.duration
    }

    pub fn major_brand(&self) -> &str {
        &self.major_brand
    }

    /// The ©too tag, if any.
    pub fn encoding_tool(&self) -> Option<&str> {
        self.encoding_tool.as_deref()
    }

    pub fn is_fragmented(&self) -> bool {
        self.fragmented
    }

    /// The movie's creation time in seconds since 1970, as FFmpeg reads it into the
    /// `creation_time` metadata (which `-c copy` carries into a new MP4's mvhd).
    pub fn creation_time(&self) -> Option<u64> {
        self.creation_time
    }

    /// The track's display matrix (FFmpeg's `AV_PKT_DATA_DISPLAYMATRIX` stream side data:
    /// tkhd's matrix times mvhd's), when it is not the identity. Video and audio tracks alike,
    /// as mov.c keeps it for every track.
    pub fn display_matrix(&self, track: usize) -> Option<[i32; 9]> {
        self.traks.get(track)?.display_matrix
    }

    /// The track's start time in its time base (FFmpeg's `AVStream.start_time` as mov.c and
    /// the first packet set it), when the track has samples.
    pub fn start_time(&self, track: usize) -> Option<i64> {
        self.traks.get(track)?.start_time
    }

    /// How far the times the track stores are ahead of the ones given here, in its time base:
    /// what its edit list takes off (its first real edit, when it has several). For a decoder
    /// that reads the file without the edit list.
    pub fn edit_shift(&self, track: usize) -> i64 {
        self.traks.get(track).map_or(0, |t| t.edit_shift.unwrap_or(t.time_offset))
    }

    /// The samples each edit of the track plays, as (the time stored, the time given here) in
    /// its time base, when it has more than one real edit; else none. For a decoder that reads
    /// the file without the edit list.
    pub fn edited(&self, track: usize) -> &[Vec<(i64, i64)>] {
        self.traks.get(track).map_or(&[], |t| if t.edited.len() > 1 { &t.edited } else { &[] })
    }

    /// How many samples the track stores, those its edit list leaves out included.
    #[cfg(windows)]
    pub fn sample_count(&self, track: usize) -> u32 {
        self.traks.get(track).map_or(0, |t| t.sample_count)
    }

    /// The track's samples in the order they are stored in, with the times of their packets.
    #[cfg(feature = "platform")]
    pub fn stored_pictures(&self, track: usize) -> Vec<super::shown::Stored> {
        let Some(t) = self.traks.get(track) else { return Vec::new() };
        let next = |i: usize| t.index.get(i + 1).map_or(t.duration, |n| n.ts);
        let one = |(i, s): (usize, &Sample)| {
            let (offset, duration) = match s.tts {
                Some((o, d)) => (if t.has_ctts { t.dts_shift.saturating_add(o) } else { 0 }, if t.has_stts { d } else { 0 }),
                None => (0, 0),
            };
            let duration = if duration == 0 && !(t.has_ctts && s.tts.is_some()) { (next(i).saturating_sub(s.ts)).max(0) } else { duration };
            super::shown::Stored { pts: s.ts.saturating_add(offset), dts: s.ts, duration, keyframe: s.keyframe, hidden: s.discard }
        };
        t.index.iter().enumerate().map(one).collect()
    }

    /// The first 64 KiB of a stored sample; none when the file can't be read there.
    #[cfg(feature = "worker")]
    pub fn start_of(&mut self, track: usize, sample: usize) -> Option<Vec<u8>> {
        let s = self.traks.get(track)?.index.get(sample)?;
        let mut data = vec![0; s.size.min(1 << 16) as usize];
        self.r.seek(SeekFrom::Start(s.pos)).ok()?;
        self.r.read_exact(&mut data).ok()?;
        Some(data)
    }

    /// Where the track plays on from the place it was moved to: how many of its shown samples
    /// are stored before that, and the first time shown in the same part of its edit list.
    pub fn plays_on(&self, track: usize) -> Option<(usize, i64)> {
        let t = self.traks.get(track)?;
        let part = t.index.get(t.current)?.part;
        let before = t.index[..t.current].iter().filter(|s| !s.discard).count();
        let pts = |s: &Sample| s.ts.saturating_add(if t.has_ctts { s.tts.map_or(0, |(o, _)| t.dts_shift.saturating_add(o)) } else { 0 });
        let first = t.index[t.current..].iter().take_while(|s| s.part == part).filter(|s| !s.discard).map(pts).min()?;
        Some((before, first))
    }

    /// The rate FFmpeg takes the track's pictures to be made in, see [`super::rate`].
    #[cfg(feature = "platform")]
    pub fn guessed_rate(&self, track: usize) -> Option<Rational> {
        self.rate_by(track, super::rate::guess)
    }

    /// The rate a video track's pictures are made in (FFmpeg's `r_frame_rate`).
    #[cfg(feature = "platform")]
    pub fn made_rate(&self, track: usize) -> Option<Rational> {
        self.rate_by(track, super::rate::made)
    }

    #[cfg(feature = "platform")]
    fn rate_by(&self, track: usize, rate: fn(&super::rate::Track) -> Rational) -> Option<Rational> {
        let (t, i) = (self.traks.get(track)?, self.tracks.get(track)?);
        let TrackKind::Video { frame_rate: Some(average), .. } = i.kind else { return None };
        let packets: Vec<(i64, i64)> = self.stored_pictures(track).iter().map(|p| (p.dts, p.duration)).collect();
        let first: Vec<i64> = packets.iter().take(100).map(|p| p.0).collect();
        let stored = if t.stored_dts.is_empty() { &first } else { &t.stored_dts };
        let h264 = i.codec == Codec::H264;
        let codec = if h264 { crate::colour::h264_rate(&i.extradata).map(|(n, d)| Rational::new(n as i64, d as i64)) } else { None };
        Some(rate(&super::rate::Track { tb: i.time_base, stored, packets: &packets, average, codec, h264, unreliable: h264 || i.codec == Codec::Hevc }))
    }

    /// The muxer settings that reproduce this track's sample entry when remuxing (what
    /// ffmpeg carries over from the demuxer to movenc with `-c copy`).
    pub fn mux_options(&self, track: usize) -> Mp4TrackOptions {
        let Some(t) = self.traks.get(track) else { return Mp4TrackOptions::default() };
        let s = t.stsd.clone().unwrap_or_default();
        Mp4TrackOptions {
            sample_aspect_ratio: s.pasp.filter(|p| p.0 != 0 && p.1 != 0).map(|(h, v)| Rational::new(h as i64, v as i64)),
            color: s.colr,
            field_order: s.fiel,
            compressor_name: s.compressor.clone(),
            bit_rate: t.bit_rate,
            cpb: None,
            language: t.language.clone(),
            handler_name: t.handler_name.clone(),
            vpcc: s.vpcc,
        }
    }

    fn read_top_level(&mut self) -> Result<()> {
        let mut pos = 0u64;
        let mut found_moov = false;
        let mut brands = Brands { isom: false, qt_compatible: false };
        let mut moofs: Vec<(u64, u64)> = Vec::new();
        while pos + 8 <= self.file_size {
            self.r.seek(SeekFrom::Start(pos))?;
            let mut h = [0u8; 16];
            self.r.read_exact(&mut h[..8])?;
            let mut size = u32::from_be_bytes([h[0], h[1], h[2], h[3]]) as u64;
            let ty = [h[4], h[5], h[6], h[7]];
            let mut hdr = 8u64;
            if size == 1 {
                if pos + 16 > self.file_size {
                    break;
                }
                self.r.read_exact(&mut h[8..16])?;
                size = u64::from_be_bytes([h[8], h[9], h[10], h[11], h[12], h[13], h[14], h[15]]);
                hdr = 16;
            } else if size == 0 {
                size = self.file_size - pos;
            }
            if pos == 0 && (size < hdr || !ty.iter().all(|b| b.is_ascii_graphic() || *b == b' ')) {
                bail!("mp4: not an MP4 / MOV file");
            }
            if size < hdr {
                break; // damaged tail
            }
            let end = pos.saturating_add(size).min(self.file_size);
            let body_len = end - pos - hdr;
            match &ty {
                b"ftyp" => {
                    let body = self.read_body(pos + hdr, body_len.min(4096))?;
                    ensure!(body.len() >= 8, "mp4: ftyp too short");
                    self.major_brand = String::from_utf8_lossy(&body[..4]).into_owned();
                    brands.isom = &body[..4] != b"qt  ";
                    brands.qt_compatible = body[8..].as_chunks::<4>().0.iter().any(|c| c == b"qt  ");
                }
                b"moov" if !found_moov => {
                    ensure!(body_len <= MAX_HEADER_BOX, "mp4: moov too large");
                    let body = self.read_body(pos + hdr, body_len)?;
                    self.parse_moov(&body, brands)?;
                    found_moov = true;
                }
                b"moof" => moofs.push((pos, end)),
                _ => {}
            }
            pos = end;
        }
        ensure!(found_moov, "mp4: moov atom not found");
        if self.major_brand.is_empty() {
            self.major_brand = "qt  ".into();
        }
        if !moofs.is_empty() {
            self.fragmented = true;
            for (start, end) in moofs {
                ensure!(end - start <= MAX_HEADER_BOX, "mp4: moof too large");
                let body = self.read_body(start, end - start)?;
                if let Err(e) = self.parse_moof(&body, start) {
                    log::warn!("mp4: damaged fragment at {start}: {e:#}");
                    break;
                }
            }
        }
        self.finish_tracks();
        self.tell_mp2();
        Ok(())
    }

    /// MP2 and MP3 have the same number here: the first frame's header tells them apart. (The codec
    /// stays, which is how both are written; see [`crate::decode::is_mp2`].)
    fn tell_mp2(&mut self) {
        for i in 0..self.tracks.len() {
            if self.tracks[i].codec != Codec::Mp3 {
                continue;
            }
            let places: Vec<u64> = self.traks[i].index.iter().take(64).map(|s| s.pos).collect();
            if places.into_iter().find_map(|at| layer_two(&self.read_body(at, 3).ok()?)) == Some(true) {
                self.tracks[i].codec_tag = "mp2 ".into();
            }
        }
    }

    fn read_body(&mut self, pos: u64, len: u64) -> Result<Vec<u8>> {
        self.r.seek(SeekFrom::Start(pos))?;
        let mut v = vec![0u8; len as usize];
        self.r.read_exact(&mut v).context("mp4: truncated box")?;
        Ok(v)
    }

    fn parse_moov(&mut self, d: &[u8], brands: Brands) -> Result<()> {
        let mut movie_ts = 0i64;
        let mut movie_matrix = IDENTITY_MATRIX;
        let mut trexes: Vec<(u32, Trex)> = Vec::new();
        for b in boxes(d) {
            let (ty, body) = b?;
            match &ty {
                b"mvhd" => {
                    let mut c = Rd::new(body);
                    let v = c.u8()?;
                    c.skip(3)?;
                    // mov_metadata_creation_time
                    let mut ctime = if v == 1 { c.u64()? } else { c.u32()? as u64 };
                    c.skip(if v == 1 { 8 } else { 4 })?;
                    if ctime != 0 {
                        if ctime >= 2_082_844_800 {
                            ctime -= 2_082_844_800;
                        }
                        if ctime.checked_mul(1_000_000).is_some_and(|us| us <= i64::MAX as u64) {
                            self.creation_time = Some(ctime);
                        }
                    }
                    movie_ts = c.u32()? as i32 as i64;
                    if movie_ts <= 0 {
                        movie_ts = 1;
                    }
                    // mov_read_mvhd: duration, rate, volume, reserved, then the matrix
                    if c.skip(if v == 1 { 8 } else { 4 } + 4 + 2 + 10).is_ok() {
                        let mut m = [[0i32; 3]; 3];
                        let mut ok = true;
                        for row in &mut m {
                            for x in row.iter_mut() {
                                match c.u32() {
                                    Ok(u) => *x = u as i32,
                                    Err(_) => ok = false,
                                }
                            }
                        }
                        if ok {
                            movie_matrix = m;
                        }
                    }
                }
                b"trak" => {
                    let mut t = Trak { movie_matrix, ..Trak::default() };
                    parse_trak(body, &mut t, brands)?;
                    self.traks.push(t);
                }
                b"mvex" => {
                    for b in boxes(body) {
                        let (ty, body) = b?;
                        if &ty == b"trex" {
                            let mut c = Rd::new(body);
                            c.skip(4)?;
                            let id = c.u32()?;
                            c.u32()?; // sample description index
                            trexes.push((id, Trex { duration: c.u32()?, size: c.u32()?, flags: c.u32()? }));
                        }
                    }
                }
                b"udta" => {
                    if let Some(tool) = find_too(body) {
                        self.encoding_tool = Some(tool);
                    }
                }
                _ => {}
            }
        }
        for (id, trex) in trexes {
            if let Some(t) = self.traks.iter_mut().find(|t| t.track_id == id) {
                t.trex = trex;
            }
        }
        for t in &mut self.traks {
            if sanity_ok(t) {
                build_index(t, movie_ts, self.file_size);
            } else {
                log::warn!("mp4: track {} has an incomplete sample table, ignoring its samples", t.track_id);
            }
        }
        Ok(())
    }

    /// `mov_read_moof` / `mov_read_traf` / `mov_read_trun` (fragment samples appended to the
    /// index; `d` holds the whole moof box).
    fn parse_moof(&mut self, d: &[u8], moof_pos: u64) -> Result<()> {
        let (_, body) = boxes(d).next().context("mp4: empty moof")??;
        for b in boxes(body) {
            let (ty, body) = b?;
            if &ty != b"traf" {
                continue;
            }
            let mut ti: Option<usize> = None;
            let mut base = moof_pos;
            let (mut dur, mut size, mut flags) = (0u32, 0u32, 0u32);
            let mut tfdt: Option<i64> = None;
            for b in boxes(body) {
                let (ty, body) = b?;
                let mut c = Rd::new(body);
                match &ty {
                    b"tfhd" => {
                        c.skip(1)?;
                        let fl = c.u24()?;
                        let id = c.u32()?;
                        let Some(i) = self.traks.iter().position(|t| t.track_id == id && t.time_scale > 0) else { bail!("mp4: tfhd for unknown track {id}") };
                        let trex = self.traks[i].trex;
                        ti = Some(i);
                        base = if fl & 0x01 != 0 { c.u64()? } else { moof_pos };
                        if fl & 0x02 != 0 {
                            c.u32()?;
                        }
                        dur = if fl & 0x08 != 0 { c.u32()? } else { trex.duration };
                        size = if fl & 0x10 != 0 { c.u32()? } else { trex.size };
                        flags = if fl & 0x20 != 0 { c.u32()? } else { trex.flags };
                    }
                    b"tfdt" => {
                        let v = c.u8()?;
                        c.skip(3)?;
                        tfdt = Some(if v == 1 { c.u64()? as i64 } else { c.u32()? as i64 });
                    }
                    b"trun" => {
                        let Some(i) = ti else { bail!("mp4: trun without tfhd") };
                        let t = &mut self.traks[i];
                        c.u8()?; // version: the offsets are read as signed either way
                        let fl = c.u24()?;
                        let count = c.u32()?;
                        let data_offset = if fl & 0x01 != 0 { c.u32()? as i32 as i64 } else { 0 };
                        let first_flags = if fl & 0x04 != 0 { Some(c.u32()?) } else { None };
                        let per = 4 * ((fl & 0x100 != 0) as u64 + (fl & 0x200 != 0) as u64 + (fl & 0x400 != 0) as u64 + (fl & 0x800 != 0) as u64);
                        ensure!(per * count as u64 <= c.left() as u64, "mp4: trun larger than its box");
                        ensure!(t.index.len() as u64 + count as u64 <= self.file_size, "mp4: trun has more samples than the file has bytes");
                        let mut offset = base.wrapping_add(data_offset as u64);
                        let mut dts = match tfdt.take() {
                            Some(v) => v,
                            None => t.frag_end.unwrap_or(0),
                        };
                        for k in 0..count {
                            let mut sd = if fl & 0x100 != 0 { c.u32()? } else { dur };
                            let ss = if fl & 0x200 != 0 { c.u32()? } else { size };
                            let sf = if fl & 0x400 != 0 {
                                c.u32()?
                            } else if k == 0
                                && let Some(f) = first_flags
                            {
                                f
                            } else {
                                flags
                            };
                            let cts = if fl & 0x800 != 0 { c.u32()? as i32 as i64 } else { 0 };
                            if sd > MAX_STTS_DELTA {
                                sd = 1;
                            }
                            if fl & 0x800 != 0 {
                                t.has_ctts = true;
                                if cts < 0 {
                                    t.dts_shift = t.dts_shift.max(-cts.max(i32::MIN as i64 + 1));
                                }
                            }
                            let keyframe = sf & (0x0001_0000 | 0x0100_0000) == 0;
                            t.index.push(Sample { pos: offset, size: ss, ts: dts, keyframe, discard: false, part: 0, tts: Some((cts, sd as i64)) });
                            t.frag_samples += 1;
                            t.has_stts = true;
                            offset = offset.wrapping_add(ss as u64);
                            dts = dts.saturating_add(sd as i64);
                        }
                        t.frag_end = Some(dts);
                        base = offset;
                    }
                    _ => {}
                }
            }
        }
        Ok(())
    }

    /// Fragment timestamps (`dts - time_offset`, as mov_read_trun), stream start times, the
    /// Track records and the duration.
    fn finish_tracks(&mut self) {
        for t in &mut self.traks {
            if t.frag_samples > 0 {
                let first = t.index.len() - t.frag_samples;
                for s in &mut t.index[first..] {
                    s.ts = s.ts.saturating_sub(t.time_offset);
                }
                if t.duration <= 0 {
                    let l = t.index[t.index.len() - 1];
                    t.duration = l.ts.saturating_add(l.tts.map(|x| x.1).unwrap_or(0)).saturating_sub(t.index[first].ts);
                }
            }
            if t.start_time.is_none()
                && let Some(s) = t.index.first()
            {
                t.start_time = Some(s.ts.saturating_add(t.dts_shift).saturating_add(if t.has_ctts { s.tts.map(|x| x.0).unwrap_or(0) } else { 0 }));
            }
        }
        self.tracks = self.traks.iter().map(make_track).collect();
        // update_stream_timings
        let (mut start, mut end, mut dur) = (i64::MAX, i64::MIN, i64::MIN);
        for t in &self.traks {
            if t.time_scale <= 0 {
                continue;
            }
            if let Some(st) = t.start_time {
                let s1 = rescale(st, AV_TIME_BASE, t.time_scale);
                start = start.min(s1);
                end = end.max(s1.saturating_add(rescale(t.duration, AV_TIME_BASE, t.time_scale)));
            }
            dur = dur.max(rescale(t.duration, AV_TIME_BASE, t.time_scale));
        }
        if start != i64::MAX && end != i64::MIN && end >= start {
            dur = dur.max(end.saturating_sub(start));
        }
        self.duration = (dur > 0).then_some(dur as f64 / AV_TIME_BASE as f64);
    }

    /// The next packet (`mov_find_next_sample`: by file position within a second of dts,
    /// else by dts), None at the end.
    pub fn next_packet(&mut self) -> Result<Option<Packet>> {
        Ok(self.next_packet_ext()?.map(|(p, _)| p))
    }

    /// The samples at the end of the Opus packet last given that FFmpeg's decoder doesn't play:
    /// its own length (20 ms, say) is more than the file gives it. Copying leaves them out of
    /// account (see `discard_padding`).
    pub fn opus_discard(&self) -> u32 {
        self.opus_discard
    }

    /// Of the packet last given: which of the edit list's parts it is in, from 0, and whether
    /// it is only there for later ones to be decoded.
    pub fn last_packet(&self) -> (u32, bool) {
        self.last
    }

    /// [`next_packet`](Self::next_packet) with the flags and side data ffmpeg's demuxer gives
    /// the packet: the discard padding of the last audio packet (the samples past the track's
    /// end) and the sdtp disposable flag. `Mp4Writer::write_packet_ext` takes them, so a remux
    /// keeps the track length and sdtp as `ffmpeg -c copy` does.
    pub fn next_packet_ext(&mut self) -> Result<Option<(Packet, PacketExtra)>> {
        let mut best: Option<(usize, u64, i64)> = None;
        for (i, t) in self.traks.iter().enumerate() {
            let Some(s) = t.index.get(t.current) else { continue };
            let dts = rescale(s.ts, AV_TIME_BASE, t.time_scale.max(1));
            match best {
                None => best = Some((i, s.pos, dts)),
                Some((_, bpos, bdts)) => {
                    let diff = (bdts as i128 - dts as i128).unsigned_abs();
                    if (diff <= AV_TIME_BASE as u128 && s.pos < bpos) || (diff > AV_TIME_BASE as u128 && dts < bdts) {
                        best = Some((i, s.pos, dts));
                    }
                }
            }
        }
        let Some((ti, _, _)) = best else { return Ok(None) };
        let t = &mut self.traks[ti];
        let idx = t.current;
        t.current += 1;
        let s = t.index[idx];
        // mov_finalize_packet
        let dts = s.ts;
        let mut duration = 0i64;
        if t.has_stts
            && let Some((_, d)) = s.tts
        {
            duration = d;
        }
        let pts = if t.has_ctts
            && let Some((o, _)) = s.tts
        {
            dts.saturating_add(t.dts_shift.saturating_add(o))
        } else {
            if duration == 0 {
                let next = t.index.get(t.current).map(|n| n.ts).unwrap_or(t.duration);
                if next >= dts {
                    duration = next - dts;
                }
            }
            dts
        };
        let end = s.pos.checked_add(s.size as u64);
        ensure!(end.is_some_and(|e| e <= self.file_size), "mp4: track {ti}, offset {:#x}: partial file", s.pos);
        let mut data = vec![0u8; s.size as usize];
        self.r.seek(SeekFrom::Start(s.pos))?;
        self.r.read_exact(&mut data).map_err(|e| {
            // a short read is a cut-off file; anything else is the system's read error
            let what = if e.kind() == std::io::ErrorKind::UnexpectedEof { "partial file".to_string() } else { format!("read error: {e}") };
            anyhow!("mp4: track {ti}, offset {:#x}: {what}", s.pos)
        })?;
        let mut discard_padding = 0u32;
        let mut opus_end = None;
        if let (b"soun", Some(sr)) = (&t.handler, t.stsd.as_ref().map(|s| s.sample_rate as i64).filter(|&r| r > 0)) {
            let tb = t.time_scale;
            let to_samples = |ts: i64| rescale(ts, sr, tb);
            if t.frag_samples == 0 && t.current >= t.index.len() {
                // mov_read_packet: where the samples past the track's end start
                let d = if t.duration < pts { 0 } else { duration.min(t.duration.saturating_sub(pts)) };
                if t.first_discard == 0 {
                    t.first_discard = to_samples(pts).saturating_add(to_samples(d));
                }
                if t.last_discard == 0 {
                    t.last_discard = to_samples(t.duration);
                }
            }
            // read_frame_internal (demux.c)
            if t.first_discard != 0 {
                let stsd = t.stsd.as_ref();
                let codec = audio_codec(stsd.unwrap_or(&Stsd::default()));
                let frame_size = match codec {
                    // 960 or 1024, doubled with SBR (see asc::frame_size)
                    Codec::Aac => stsd.and_then(|s| crate::audio::asc::frame_size(&s.extradata)).unwrap_or(1024) as i64,
                    Codec::Mp3 => 1152,
                    // What the frames themselves hold, which FFmpeg's parser counts.
                    _ if stsd.is_some_and(|s| matches!(&s.format, b"ac-3" | b"ec-3") || matches!(s.oti, Some(0xA5 | 0xA6))) => crate::audio::ac3::packet_samples(&data) as i64,
                    _ => 0,
                };
                let sample = to_samples(pts);
                let dur = to_samples(duration).max(frame_size);
                let end_sample = sample.saturating_add(dur);
                if codec == Codec::Opus && sample < t.last_discard {
                    opus_end = Some(t.first_discard.saturating_sub(sample));
                }
                // movenc only uses it when the stream has a frame size, which after
                // avformat_find_stream_info is the case for AAC, MP3 and AC-3, not Opus: report it
                // for those only, so a remux matches `ffmpeg -c copy`
                if frame_size > 0 && dur > 0 && end_sample >= t.first_discard && sample < t.last_discard {
                    discard_padding = end_sample.saturating_sub(t.first_discard).min(dur).clamp(0, u32::MAX as i64) as u32;
                }
            }
        }
        // mov_read_packet: sdtp, indexed by the position in the (edit-list fixed) index
        let disposable = t.sdtp.get(t.current - 1).is_some_and(|&f| (f >> 2) & 3 == 2);
        self.last = (s.part, s.discard);
        self.opus_discard = match (opus_end, crate::mux::ogg::opus_packet_samples(&data)) {
            (Some(end), Some(n)) => (n as i64).saturating_sub(end).clamp(0, n as i64) as u32,
            _ => 0,
        };
        let extra = PacketExtra { discard_padding: (discard_padding > 0).then_some(discard_padding), disposable, hidden: s.discard };
        Ok(Some((Packet { track: ti, pts, dts, duration, keyframe: s.keyframe, data }, extra)))
    }

    /// Seeks every track to the keyframe at or before `time_secs`, as
    /// `av_seek_frame(s, -1, t, AVSEEK_FLAG_BACKWARD)` does with mov's
    /// seek_streams_individually: the default track (the first video one) first, the others to
    /// the time of the sample it landed on.
    pub fn seek(&mut self, time_secs: f64) -> Result<()> {
        ensure!(time_secs.is_finite() && time_secs.abs() < 1e12, "mp4: bad seek time");
        let si = self.default_track().context("mp4: nothing to seek in")?;
        let ts_us = (time_secs * AV_TIME_BASE as f64).round() as i64;
        let ts = rescale(ts_us, self.traks[si].time_scale, AV_TIME_BASE);
        let sample = seek_stream(&mut self.traks[si], ts)?;
        let seek_ts = self.traks[si].index[sample].ts;
        let from = self.traks[si].time_scale;
        for i in 0..self.traks.len() {
            if i == si || self.traks[i].index.is_empty() {
                continue;
            }
            let ts = rescale(seek_ts, self.traks[i].time_scale, from);
            let _ = seek_stream(&mut self.traks[i], ts);
        }
        Ok(())
    }

    /// `av_find_default_stream_index` (among tracks with samples).
    fn default_track(&self) -> Option<usize> {
        let has = |t: &Trak| !t.index.is_empty();
        self.traks.iter().position(|t| t.handler == *b"vide" && has(t)).or_else(|| self.traks.iter().position(|t| t.handler == *b"soun" && has(t))).or_else(|| self.traks.iter().position(has))
    }
}

/// `mov_seek_stream` with AVSEEK_FLAG_BACKWARD.
fn seek_stream(t: &mut Trak, timestamp: i64) -> Result<usize> {
    let ts = timestamp.saturating_sub(t.min_corrected_pts.saturating_add(t.dts_shift));
    let mut sample = index_search(&t.index, ts, false);
    if sample < 0 && !t.index.is_empty() && ts < t.index[0].ts {
        sample = 0;
    }
    ensure!(sample >= 0, "mp4: no sample to seek to");
    t.current = sample as usize;
    Ok(sample as usize)
}

/// `ff_index_search_timestamp` with AVSEEK_FLAG_BACKWARD (and AVSEEK_FLAG_ANY when `any`).
fn index_search(e: &[Sample], wanted: i64, any: bool) -> i64 {
    let n = e.len() as i64;
    let (mut a, mut b) = (-1i64, n);
    if b > 0 && e[(b - 1) as usize].ts < wanted {
        a = b - 1;
    }
    while b - a > 1 {
        let mut m = (a + b) >> 1;
        while e[m as usize].discard && m < b && m < n - 1 {
            m += 1;
            if m == b && e[m as usize].ts >= wanted {
                m = b - 1;
                break;
            }
        }
        let t = e[m as usize].ts;
        if t >= wanted {
            b = m;
        }
        if t <= wanted {
            a = m;
        }
    }
    let mut m = a;
    if !any {
        while m >= 0 && m < n && !e[m as usize].keyframe {
            m -= 1;
        }
    }
    if m == n { -1 } else { m }
}

/// The parts of `sanity_checks` that decide whether the sample table can be indexed.
fn sanity_ok(t: &Trak) -> bool {
    if t.time_scale <= 0 || t.stsd.is_none() {
        return false;
    }
    if (t.chunk_offsets.is_empty() || t.stsc.is_empty()) && (t.sample_count > 0 || t.stsz_sample_size > 0) && !t.stts.is_empty() {
        return false;
    }
    true
}

fn make_track(t: &Trak) -> Track {
    let s = t.stsd.clone().unwrap_or_default();
    let mut tag = String::from_utf8_lossy(&s.format).trim_end_matches('\0').to_string();
    let (codec, kind) = match &t.handler {
        b"vide" => {
            let frame_rate = (t.nb_frames_for_fps > 0 && t.duration_for_fps > 0).then(|| {
                let (n, d) = reduce(t.time_scale as i128 * t.nb_frames_for_fps as i128, t.duration_for_fps as i128);
                Rational::new(n, d)
            });
            (video_codec(&s), TrackKind::Video { width: s.width, height: s.height, frame_rate })
        }
        b"soun" => (audio_codec(&s), TrackKind::Audio { sample_rate: s.sample_rate, channels: s.channels.min(u16::MAX as u32) as u16 }),
        _ => (Codec::Other, TrackKind::Other),
    };
    // MPEG-4's entries name other codecs by a number (RFC 6381 writes it like this).
    if codec == Codec::Other
        && let (b"mp4a", Some(oti)) = (&s.format, s.oti)
    {
        tag = format!("mp4a.{oti:02X}");
    }
    if codec == Codec::Other
        && t.handler == *b"soun"
        && let Some(n) = pcm_name(&s)
    {
        tag = n.into();
    }
    // MPEG-1 and MPEG-2 video.
    if let (b"mp4v", Some(oti @ (0x60..=0x65 | 0x6A))) = (&s.format, s.oti) {
        tag = format!("mp4v.{oti:02X}");
    }
    Track { codec, kind, time_base: Rational::new(1, t.time_scale.max(1)), extradata: s.extradata, duration: (t.duration > 0).then_some(t.duration), codec_tag: tag }
}

fn video_codec(s: &Stsd) -> Codec {
    match &s.format {
        b"avc1" | b"avc3" | b"ai5p" | b"ai5q" | b"ai55" | b"ai52" | b"ai1p" | b"ai1q" | b"ai12" | b"ai15" => Codec::H264,
        b"hvc1" | b"hev1" | b"dvh1" | b"dvhe" => Codec::Hevc,
        b"vp09" => Codec::Vp9,
        b"vp08" => Codec::Vp8,
        b"av01" => Codec::Av1,
        b"mp4v" if s.oti == Some(0x21) => Codec::H264,
        _ => Codec::Other,
    }
}

fn audio_codec(s: &Stsd) -> Codec {
    match &s.format {
        b"mp4a" => match s.oti {
            Some(0x40 | 0x66 | 0x67 | 0x68) | None => Codec::Aac,
            Some(0x69 | 0x6B) => Codec::Mp3,
            Some(0xDD) => Codec::Vorbis,
            Some(0xAD) => Codec::Opus,
            Some(_) => Codec::Other,
        },
        b"Opus" => Codec::Opus,
        b"fLaC" => Codec::Flac,
        b".mp2" | b".mp3" | b"ms\0\x50" | b"ms\0\x55" => Codec::Mp3,
        b"msVo" => Codec::Vorbis,
        _ => match pcm_name(s) {
            Some("pcm_s16le") => Codec::PcmS16le,
            Some("pcm_f32le") => Codec::PcmF32le,
            _ => Codec::Other,
        },
    }
}

/// FFmpeg's name for plain samples (mov_parse_stsd_audio, mov_read_pcmc, mov_read_enda).
fn pcm_name(s: &Stsd) -> Option<&'static str> {
    use crate::audio::pcm::name_of;
    let bits = s.bits_per_coded_sample;
    // (A width of nothing known leaves what the name says.)
    let wide = |or: u32| if matches!(bits, 8 | 24 | 32) { bits } else { or };
    match &s.format {
        b"raw " if bits == 16 => Some("pcm_s16be"),
        b"raw " => Some("pcm_u8"),
        b"\0\0\0\0" if bits == 8 => Some("pcm_u8"),
        b"\0\0\0\0" if bits == 16 => Some("pcm_s16be"),
        b"twos" => name_of(wide(16), false, !s.little),
        b"sowt" => name_of(wide(16), false, false),
        b"lpcm" => match s.lpcm_flags {
            Some(f) if f & 5 == 0 && bits <= 8 => Some("pcm_u8"),
            Some(f) => name_of(bits, f & 1 != 0, f & 2 != 0 && !s.little),
            None => name_of(wide(16), false, !s.little),
        },
        b"in24" => name_of(24, false, !s.little),
        b"in32" => name_of(32, false, !s.little),
        b"fl32" => name_of(32, true, !s.little),
        b"fl64" => name_of(64, true, !s.little),
        b"alaw" => Some("pcm_alaw"),
        b"ulaw" => Some("pcm_mulaw"),
        b"ipcm" | b"fpcm" => {
            let [_, _, _, _, little, width, ..] = s.pcmc[..] else { return None };
            let float = s.format == *b"fpcm";
            (matches!(width, 16 | 24) && !float || width == 32 || width == 64 && float).then(|| name_of(width as u32, float, little & 1 == 0))?
        }
        _ => None,
    }
}

/// `av_reduce` to INT_MAX (exact for the values MP4 headers give).
fn reduce(n: i128, d: i128) -> (i64, i64) {
    let (mut a, mut b) = (n.abs(), d.abs());
    while b != 0 {
        (a, b) = (b, a % b);
    }
    let g = a.max(1);
    let (mut n, mut d) = (n / g, d / g);
    while n > i32::MAX as i128 || d > i32::MAX as i128 {
        n /= 2;
        d = (d / 2).max(1);
    }
    (n as i64, d as i64)
}

/// The encoder string ("encoder" metadata) in a moov udta: meta / ilst / ©too (MP4) or a
/// QuickTime ©too / ©swr string (mov).
fn find_too(udta: &[u8]) -> Option<String> {
    let child = |d: &[u8], want: &[u8; 4]| boxes(d).filter_map(|b| b.ok()).find(|(ty, _)| ty == want).map(|(_, b)| b.to_vec());
    if let Some(qt) = child(udta, b"\xa9too").or_else(|| child(udta, b"\xa9swr"))
        && qt.len() >= 4
        && qt.get(4..8) != Some(b"data")
    {
        // mov_read_udta_string: 16-bit length, 16-bit language, text
        let len = u16::from_be_bytes([qt[0], qt[1]]) as usize;
        return Some(String::from_utf8_lossy(&qt[4..(4 + len).min(qt.len())]).into_owned());
    }
    let meta = child(udta, b"meta")?;
    let ilst = child(meta.get(4..)?, b"ilst")?;
    let too = child(&ilst, b"\xa9too")?;
    let data = child(&too, b"data")?;
    Some(String::from_utf8_lossy(data.get(8..)?).into_owned())
}

fn parse_trak(d: &[u8], t: &mut Trak, brands: Brands) -> Result<()> {
    for b in boxes(d) {
        let (ty, body) = b?;
        match &ty {
            b"tkhd" => {
                let mut c = Rd::new(body);
                let v = c.u8()?;
                c.skip(3)?;
                c.skip(if v == 1 { 16 } else { 8 })?;
                t.track_id = c.u32()?;
                read_tkhd_matrix(&mut c, v, t);
            }
            b"edts" => {
                for b in boxes(body) {
                    let (ty, body) = b?;
                    if &ty == b"elst" {
                        read_elst(body, t)?;
                    }
                }
            }
            b"mdia" => parse_mdia(body, t, brands)?,
            _ => {}
        }
    }
    Ok(())
}

/// mvhd's default matrix (mov.c initialises `movie_display_matrix` to it).
const IDENTITY_MATRIX: [[i32; 3]; 3] = [[1 << 16, 0, 0], [0, 1 << 16, 0], [0, 0, 1 << 30]];

/// The rest of `mov_read_tkhd` after the track id: the display matrix, combined with the
/// movie's and kept when it is not the identity. A tkhd too short for it leaves none.
fn read_tkhd_matrix(c: &mut Rd, version: u8, t: &mut Trak) {
    if c.skip(4 + if version == 1 { 8 } else { 4 } + 8 + 8).is_err() {
        return;
    }
    let mut m = [[0i32; 3]; 3];
    for row in &mut m {
        for x in row.iter_mut() {
            match c.u32() {
                Ok(u) => *x = u as i32,
                Err(_) => return,
            }
        }
    }
    let sh = [16, 16, 30];
    let mut res = [[0i32; 3]; 3];
    for (i, row) in res.iter_mut().enumerate() {
        for (j, x) in row.iter_mut().enumerate() {
            let mut sum = 0i32;
            for e in 0..3 {
                sum = sum.wrapping_add(((m[i][e] as i64 * t.movie_matrix[e][j] as i64) >> sh[e]) as i32);
            }
            *x = sum;
        }
    }
    if res != IDENTITY_MATRIX {
        let mut flat = [0i32; 9];
        for i in 0..3 {
            flat[i * 3..i * 3 + 3].copy_from_slice(&res[i]);
        }
        t.display_matrix = Some(flat);
    }
}

/// `mov_read_elst` (durations stay in the movie time scale until indexing).
fn read_elst(d: &[u8], t: &mut Trak) -> Result<()> {
    let mut c = Rd::new(d);
    let v = c.u8()?;
    c.skip(3)?;
    let count = c.u32()? as usize;
    let size = if v == 1 { 20 } else { 12 };
    let count = count.min(c.left() / size);
    t.elst.clear();
    for _ in 0..count {
        let (dur, time) = if v == 1 { (c.u64()? as i64, c.u64()? as i64) } else { (c.u32()? as i64, c.u32()? as i32 as i64) };
        c.u32()?; // rate
        ensure!(dur >= 0, "mp4: invalid edit list duration {dur}");
        t.elst.push((dur, time));
    }
    Ok(())
}

fn parse_mdia(d: &[u8], t: &mut Trak, brands: Brands) -> Result<()> {
    // hdlr first: the sample entry layout depends on the handler type
    for b in boxes(d) {
        let (ty, body) = b?;
        if &ty == b"hdlr" {
            let mut c = Rd::new(body);
            c.skip(8)?;
            t.handler = c.fourcc()?;
            let rest = body.get(24..).unwrap_or(&[]);
            // MP4 writes a C string, QuickTime a Pascal string (mov_read_hdlr)
            let name = if !brands.isom && !rest.is_empty() && rest[0] as usize == rest.len() - 1 { &rest[1..] } else { rest };
            let name = name.split(|&b| b == 0).next().unwrap_or(&[]);
            t.handler_name = String::from_utf8_lossy(name).into_owned();
        }
    }
    for b in boxes(d) {
        let (ty, body) = b?;
        match &ty {
            b"mdhd" => {
                let mut c = Rd::new(body);
                let v = c.u8()?;
                ensure!(v <= 1, "mp4: mdhd version {v}");
                c.skip(3)?;
                c.skip(if v == 1 { 16 } else { 8 })?;
                ensure!(t.time_scale == 0, "Multiple mdhd?");
                let ts = c.u32()? as i32;
                t.time_scale = if ts <= 0 { 1 } else { ts as i64 };
                let dur = if v == 1 { c.u64()? } else { c.u32()? as u64 };
                t.duration = if (v == 1 && dur == u64::MAX) || (v != 1 && dur == u32::MAX as u64) { 0 } else { dur.min(i64::MAX as u64) as i64 };
                t.language = lang_to_iso639(c.u16()?);
            }
            b"minf" => {
                for b in boxes(body) {
                    let (ty, body) = b?;
                    if &ty == b"stbl" {
                        parse_stbl(body, t, brands)?;
                    }
                }
            }
            _ => {}
        }
    }
    Ok(())
}

/// `ff_mov_lang_to_iso639` for ISO packed codes (old QuickTime codes left out).
fn lang_to_iso639(code: u16) -> String {
    if code >= 0x400 && code != 0x7fff {
        let c: Vec<u8> = (0..3).rev().map(|i| (((code >> (5 * i)) & 0x1f) as u8) + 0x60).collect();
        if c.iter().all(|b| b.is_ascii_lowercase()) {
            return String::from_utf8_lossy(&c).into_owned();
        }
    }
    String::new()
}

fn parse_stbl(d: &[u8], t: &mut Trak, brands: Brands) -> Result<()> {
    for b in boxes(d) {
        let (ty, body) = b?;
        let mut c = Rd::new(body);
        match &ty {
            b"stsd" => {
                t.stsd_version = c.u8()?;
                c.skip(3)?;
                let n = c.u32()?;
                if n > 0 && t.stsd.is_none() {
                    t.stsd = Some(parse_stsd_entry(c.rest(), t, brands)?);
                }
            }
            b"stts" => {
                c.skip(4)?;
                let n = c.u32()? as usize;
                ensure!(n <= c.left() / 8, "mp4: truncated stts");
                t.stts.clear();
                let (mut duration, mut total, mut current, mut corrected) = (0i64, 0u64, 0i64, 0i64);
                for _ in 0..n {
                    let count = c.u32()?;
                    let mut dur = c.u32()?;
                    if dur > MAX_STTS_DELTA {
                        let mag = dur as i32;
                        dur = 1;
                        corrected = corrected.saturating_add((if mag < 0 { mag as i64 } else { 1 }) * count as i64);
                    } else {
                        corrected = corrected.saturating_add((dur as i64).saturating_mul(count as i64));
                    }
                    current = current.saturating_add((dur as i64).saturating_mul(count as i64));
                    if current > corrected {
                        let drift = current.saturating_sub(corrected) / count.max(1) as i64;
                        let correction = if dur as i64 > drift { drift as u32 } else { dur.saturating_sub(1) };
                        current = current.saturating_sub((correction as i64).saturating_mul(count as i64));
                        dur -= correction;
                    }
                    t.stts.push((count, dur));
                    duration = duration.saturating_add((dur as i64).saturating_mul(count as i64));
                    total += count as u64;
                }
                if duration > 0 {
                    t.duration_for_fps = t.duration_for_fps.saturating_add(duration);
                    t.nb_frames_for_fps += total;
                    t.duration = t.duration.min(duration);
                }
            }
            b"ctts" => {
                c.skip(4)?;
                let n = c.u32()? as usize;
                ensure!(n <= c.left() / 8, "mp4: truncated ctts");
                t.ctts.clear();
                for i in 0..n {
                    let count = c.u32()? as i32;
                    let off = c.u32()? as i32;
                    if count <= 0 {
                        continue;
                    }
                    t.ctts.push((count as u32, off));
                    if i + 2 < n && off < 0 {
                        // mov_update_dts_shift
                        let off = if off == i32::MIN { off + 1 } else { off };
                        t.dts_shift = t.dts_shift.max(-(off as i64));
                    }
                }
            }
            b"sdtp" => t.sdtp = c.rest().get(4..).unwrap_or(&[]).to_vec(),
            b"stss" | b"stps" => {
                c.skip(4)?;
                let n = c.u32()? as usize;
                ensure!(n <= c.left() / 4, "mp4: truncated sync sample table");
                let v: Vec<u32> = (0..n).map(|_| c.u32()).collect::<Result<_>>()?;
                if &ty == b"stss" {
                    t.keyframe_absent = n == 0;
                    t.keyframes = v;
                } else {
                    t.stps = v;
                }
            }
            b"stsc" => {
                c.skip(4)?;
                let n = c.u32()? as usize;
                ensure!(n.saturating_mul(12) <= c.left(), "mp4: invalid stsc");
                if n == 0 || !t.stsc.is_empty() {
                    continue;
                }
                let mut v: Vec<(u32, u32, u32)> = (0..n).map(|_| Ok((c.u32()?, c.u32()?, c.u32()?))).collect::<Result<_>>()?;
                fix_stsc(&mut v);
                t.stsc = v;
            }
            b"stsz" | b"stz2" => {
                c.skip(4)?;
                let field = if &ty == b"stsz" {
                    let ss = c.u32()?;
                    if t.sample_size == 0 {
                        t.sample_size = ss;
                    }
                    t.stsz_sample_size = ss;
                    if ss != 0 {
                        t.sample_count = c.u32()?;
                        continue;
                    }
                    32
                } else {
                    c.skip(3)?;
                    c.u8()? as u32
                };
                let n = c.u32()?;
                t.sample_count = n;
                ensure!(matches!(field, 4 | 8 | 16 | 32), "mp4: sample size field {field}");
                ensure!((n as u64 * field as u64).div_ceil(8) <= c.left() as u64, "mp4: truncated sample size table");
                let mut r = BitReader::new(c.rest());
                t.sample_sizes = (0..n).map(|_| r.bits(field)).collect();
            }
            b"stco" | b"co64" => {
                c.skip(4)?;
                let n = c.u32()? as usize;
                let w = if &ty == b"co64" { 8 } else { 4 };
                ensure!(n <= c.left() / w, "mp4: truncated chunk offset table");
                t.chunk_offsets = (0..n).map(|_| if w == 8 { c.u64() } else { c.u32().map(|v| v as u64) }).collect::<Result<_>>()?;
            }
            _ => {}
        }
    }
    Ok(())
}

/// The validation loop of `mov_read_stsc`.
fn fix_stsc(v: &mut Vec<(u32, u32, u32)>) {
    let mut count = v.len();
    let mut i = count as i64 - 1;
    while i >= 0 {
        let k = i as usize;
        i -= 1;
        let first_min = k as u32 + 1;
        let bad = (k + 1 < count && v[k].0 >= v[k + 1].0) || (k > 0 && v[k].0 <= v[k - 1].0) || v[k].0 < first_min || v[k].1 < 1 || v[k].2 < 1;
        if !bad {
            continue;
        }
        if k + 1 >= count {
            if v[k].1 == 0 && k > 0 {
                count -= 1;
                continue;
            }
            v[k].0 = v[k].0.max(first_min);
            if k > 0 && v[k].0 <= v[k - 1].0 {
                v[k].0 = (v[k - 1].0 as u64 + 1).min(i32::MAX as u64) as u32;
            }
            v[k].1 = v[k].1.max(1);
            v[k].2 = v[k].2.max(1);
        } else {
            v[k] = (v[k + 1].0.saturating_sub(1).max(1), v[k + 1].1, v[k + 1].2);
        }
    }
    v.truncate(count);
}

/// Whether an MPEG sound frame is one of MP2 (or of MP3); `None` when it doesn't begin with a
/// header, as what a cut leaves of the first ones.
pub(crate) fn layer_two(b: &[u8]) -> Option<bool> {
    match b {
        [0xFF, h, r, ..] if matches!(h & 0xE6, 0xE2 | 0xE4) && h & 0x18 != 8 && !matches!(r >> 4, 0 | 15) && r & 12 != 12 => Some(h & 6 == 4),
        _ => None,
    }
}

/// FFmpeg takes a codec's name in other letters too (utils.c `ff_codec_get_id`): what it copies from
/// a transport stream to a MOV is called "AC-3".
fn usual_case(tag: [u8; 4]) -> [u8; 4] {
    const NAMES: [&[u8; 4]; 13] = [b"ac-3", b"ec-3", b"mp4a", b"alac", b"fLaC", b"Opus", b"avc1", b"hvc1", b"hev1", b"mp4v", b"av01", b"vp09", b"jpeg"];
    NAMES.into_iter().find(|n| n.eq_ignore_ascii_case(&tag)).copied().unwrap_or(tag)
}

/// The first sample entry (`ff_mov_read_stsd_entries`).
fn parse_stsd_entry(d: &[u8], t: &mut Trak, brands: Brands) -> Result<Stsd> {
    let size = Rd::new(d).u32()? as usize;
    ensure!(size > 7 && size <= d.len(), "invalid size {size} in stsd");
    let entry = &d[..size];
    let mut c = Rd::new(entry);
    c.skip(4)?;
    let mut s = Stsd { format: usual_case(c.fourcc()?), ..Default::default() };
    if size >= 16 {
        c.skip(8)?;
    }
    let mut children_at = c.p;
    match &t.handler {
        b"vide" => {
            // mov_parse_stsd_video
            c.skip(16)?;
            s.width = c.u16()? as u32;
            s.height = c.u16()? as u32;
            c.skip(14)?;
            let len = (c.u8()? as usize).min(31);
            let name = c.bytes(31)?;
            s.compressor = String::from_utf8_lossy(&name[..len]).trim_end_matches('\0').to_string();
            s.bits_per_coded_sample = c.u16()? as u32;
            c.u16()?; // color table id
            children_at = c.p;
        }
        b"soun" => {
            // mov_parse_stsd_audio
            let version = c.u16()?;
            c.skip(6)?;
            s.channels = c.u16()? as u32;
            s.bits_per_coded_sample = c.u16()? as u32;
            c.u16()?; // compression id
            c.u16()?; // packet size
            s.sample_rate = c.u32()? >> 16;
            if !brands.isom || brands.qt_compatible || (t.stsd_version == 0 && version > 0) {
                if version == 1 {
                    s.samples_per_frame = c.u32()?;
                    c.u32()?;
                    s.bytes_per_frame = c.u32()?;
                    c.u32()?;
                } else if version == 2 {
                    c.u32()?;
                    let sr = f64::from_bits(c.u64()?);
                    ensure!((0.0..=i32::MAX as f64).contains(&sr), "Invalid sample rate {sr}");
                    s.sample_rate = sr as u32;
                    s.channels = c.u32()?;
                    c.u32()?;
                    s.bits_per_coded_sample = c.u32()?;
                    s.lpcm_flags = Some(c.u32()?);
                    s.bytes_per_frame = c.u32()?;
                    s.samples_per_frame = c.u32()?;
                }
            }
            // sc->sample_size for raw PCM (the chunk-based audio index)
            if let Some(p) = pcm_name(&s).and_then(|n| crate::audio::pcm::Pcm::new(n, s.sample_rate, s.channels.min(u16::MAX as u32) as u16)) {
                t.sample_size = p.frame() as u32;
            }
            children_at = c.p;
        }
        _ => {}
    }
    if children_at + 8 <= entry.len() {
        parse_entry_children(&entry[children_at..], &mut s)?;
    }
    // ff_mp4_read_dec_config_descr: AAC parameters from the AudioSpecificConfig
    if t.handler == *b"soun" && audio_codec(&s) == Codec::Aac && s.oti.is_some() && !s.extradata.is_empty() {
        let (sample_rate, channels) = aac_config(&s.extradata)?;
        s.channels = channels;
        s.sample_rate = sample_rate;
    }
    Ok(s)
}

/// The boxes after a sample entry's fixed fields (avcC, hvcC, esds, dOps, wave, pasp...).
fn parse_entry_children(d: &[u8], s: &mut Stsd) -> Result<()> {
    for b in boxes(d) {
        let Ok((ty, body)) = b else { break }; // trailing junk in sample entries is common
        match &ty {
            b"avcC" | b"hvcC" | b"av1C" => {
                if s.extradata.is_empty() {
                    s.extradata = body.to_vec();
                }
            }
            b"glbl" if s.format == *b"msVo" => s.extradata = body.to_vec(),
            b"vpcC" => s.vpcc = body.to_vec(),
            b"pcmC" => s.pcmc = body.to_vec(),
            b"enda" => s.little = body.get(1).is_some_and(|b| *b == 1),
            b"esds" => read_esds(body, s)?,
            b"wave" => parse_entry_children(body, s)?,
            b"dOps" => {
                // mov_read_dops: OpusSpecificBox to an Ogg OpusHead
                ensure!(body.len() >= 11 && body.len() < 1 << 30, "mp4: invalid dOps");
                ensure!(body[0] == 0, "unsupported OpusSpecificBox version");
                let mut x = Vec::with_capacity(body.len() + 8);
                x.extend_from_slice(b"OpusHead");
                x.push(1);
                x.extend_from_slice(&body[1..]);
                let pre = u16::from_be_bytes([x[10], x[11]]);
                x[10..12].copy_from_slice(&pre.to_le_bytes());
                let rate = u32::from_be_bytes([x[12], x[13], x[14], x[15]]);
                x[12..16].copy_from_slice(&rate.to_le_bytes());
                let gain = u16::from_be_bytes([x[16], x[17]]);
                x[16..18].copy_from_slice(&gain.to_le_bytes());
                s.extradata = x;
            }
            b"dfLa" => {
                // mov_read_dfla: the STREAMINFO block
                if body.len() >= 8 + 34 && body[4] & 0x7f == 0 && u32::from_be_bytes([0, body[5], body[6], body[7]]) == 34 {
                    s.extradata = body[8..8 + 34].to_vec();
                }
            }
            b"pasp" => {
                let mut c = Rd::new(body);
                if let (Ok(h), Ok(v)) = (c.u32(), c.u32()) {
                    s.pasp = Some((h, v));
                }
            }
            b"colr" => {
                let mut c = Rd::new(body);
                if let Ok(kind) = c.fourcc()
                    && (&kind == b"nclx" || &kind == b"nclc")
                    && let (Ok(p), Ok(tr), Ok(m)) = (c.u16(), c.u16(), c.u16())
                {
                    let full = &kind == b"nclx" && c.u8().map(|b| b & 0x80 != 0).unwrap_or(false);
                    s.colr = Some(ColorInfo { primaries: p, transfer: tr, matrix: m, full_range: full });
                }
            }
            b"fiel" if body.len() >= 2 => {
                s.fiel = match (body[0], body[1]) {
                    (1, _) => Some(FieldOrder::Progressive),
                    (2, 1) => Some(FieldOrder::Tt),
                    (2, 6) => Some(FieldOrder::Bb),
                    (2, 9) => Some(FieldOrder::Tb),
                    (2, 14) => Some(FieldOrder::Bt),
                    _ => None,
                };
            }
            _ => {}
        }
    }
    Ok(())
}

/// `ff_mov_read_esds` + `ff_mp4_read_dec_config_descr`.
fn read_esds(d: &[u8], s: &mut Stsd) -> Result<()> {
    let mut c = Rd::new(d);
    c.skip(4)?;
    let (tag, _) = read_descr(&mut c)?;
    if tag == 0x03 {
        c.u16()?;
        let flags = c.u8()?;
        if flags & 0x80 != 0 {
            c.u16()?;
        }
        if flags & 0x40 != 0 {
            let n = c.u8()? as usize;
            c.skip(n)?;
        }
        if flags & 0x20 != 0 {
            c.u16()?;
        }
    } else {
        c.u16()?;
    }
    let (tag, _) = read_descr(&mut c)?;
    if tag == 0x04 {
        let oti = c.u8()?;
        c.u8()?;
        c.skip(3)?;
        c.u32()?;
        s.esds_bit_rate = c.u32()? as u64;
        s.oti = Some(oti);
        let Ok((tag, len)) = read_descr(&mut c) else { return Ok(()) };
        if tag == 0x05 {
            if oti == 0x69 || oti == 0x6b {
                return Ok(());
            }
            ensure!(len > 0 && len <= 1 << 30, "mp4: invalid decoder specific info");
            s.extradata = c.bytes(len as usize)?.to_vec();
        }
    }
    Ok(())
}

/// `ff_mp4_read_descr`.
fn read_descr(c: &mut Rd) -> Result<(u8, u32)> {
    let tag = c.u8()?;
    let mut len = 0u32;
    for _ in 0..4 {
        let b = c.u8()?;
        len = (len << 7) | (b & 0x7f) as u32;
        if b & 0x80 == 0 {
            break;
        }
    }
    Ok((tag, len))
}

/// (sample rate, channels) from an AudioSpecificConfig, as `ff_mp4_read_dec_config_descr`
/// takes them from `avpriv_mpeg4audio_get_config2` (with the sync extension: SBR signalled
/// after the core config gives the SBR rate).
fn aac_config(asc: &[u8]) -> Result<(u32, u32)> {
    crate::audio::asc::demuxed(asc)
}

/// `mov_build_index`, then `mov_fix_index` when there is an edit list.
fn build_index(t: &mut Trak, movie_ts: i64, file_size: u64) {
    let Some(stsd) = t.stsd.clone() else { return };
    let is_audio = t.handler == *b"soun";
    // edit durations to the track time scale (get_edit_list_entry)
    for e in &mut t.elst {
        let mut d = rescale(e.0, t.time_scale, movie_ts.max(1));
        if d < 0 || e.1 > i64::MAX - d {
            d = 0;
        }
        e.0 = d;
    }
    // sc->time_offset from the first edits (used by fragments)
    let (mut empty, mut start, mut start_idx) = (0i64, 0i64, 0usize);
    for (i, &(dur, time)) in t.elst.iter().enumerate() {
        if i == 0 && time == -1 {
            empty = dur;
            start_idx = 1;
        } else if i == start_idx && time >= 0 {
            start = time;
        }
    }
    if empty != 0 || start != 0 {
        t.time_offset = start - empty;
        t.min_corrected_pts = start;
    }
    // the duration for the bit rate is st->duration at this point (mdhd capped by stts)
    let bitrate_duration = t.duration;
    let mut current_dts: i64 = -t.dts_shift;
    let mut stream_size: u64 = 0;
    t.has_ctts = !t.ctts.is_empty();
    t.has_stts = !t.stts.is_empty();
    let pcm_chunks = is_audio && t.stts.len() == 1 && t.stts[0].1 == 1;
    if !pcm_chunks {
        if t.sample_count == 0 {
            t.bit_rate = stsd.esds_bit_rate;
            return;
        }
        // mov_merge_tts_data: one (offset, duration) per sample
        // a sample takes at least a byte of the file (caps the index of damaged headers)
        let n = (t.sample_count as u64).min(file_size) as usize;
        let cap = n.min(1 << 24);
        let mut offs: Vec<i64> = Vec::with_capacity(if t.has_ctts { cap } else { 0 });
        'c: for &(count, off) in &t.ctts {
            for _ in 0..count {
                if offs.len() >= n {
                    break 'c;
                }
                offs.push(off as i64);
            }
        }
        let mut durs: Vec<i64> = Vec::with_capacity(cap);
        's: for &(count, dur) in &t.stts {
            for _ in 0..count {
                if durs.len() >= n {
                    break 's;
                }
                durs.push(dur as i64);
            }
        }
        let tts_count = offs.len().max(durs.len());
        let key_off = (t.keyframes.first().is_some_and(|&k| k > 0) || t.stps.first().is_some_and(|&k| k > 0)) as u32;
        let (mut stsc_index, mut stss_index, mut stps_index, mut stts_index) = (0usize, 0usize, 0usize, 0usize);
        let mut current_sample = 0u32;
        let mut index = Vec::with_capacity(cap);
        'chunks: for i in 0..t.chunk_offsets.len() {
            let mut offset = t.chunk_offsets[i];
            while stsc_index + 1 < t.stsc.len() && i as u32 + 1 == t.stsc[stsc_index + 1].0 {
                stsc_index += 1;
            }
            let Some(&(_, per_chunk, _)) = t.stsc.get(stsc_index) else { break };
            let next_offset = t.chunk_offsets.get(i + 1).copied().unwrap_or(u64::MAX);
            if next_offset > offset && t.sample_size > 0 && t.sample_size < t.stsz_sample_size && per_chunk as u64 * t.stsz_sample_size as u64 > next_offset - offset {
                log::warn!("STSZ sample size {} invalid (too large), ignoring", t.stsz_sample_size);
                t.stsz_sample_size = t.sample_size;
            }
            if t.stsz_sample_size > 0 && t.stsz_sample_size < t.sample_size {
                log::warn!("STSZ sample size {} invalid (too small), ignoring", t.stsz_sample_size);
                t.stsz_sample_size = t.sample_size;
            }
            for j in 0..per_chunk {
                if current_sample as usize >= n {
                    log::error!("wrong sample count");
                    break 'chunks;
                }
                let mut keyframe = false;
                if !t.keyframe_absent && (t.keyframes.is_empty() || t.keyframes.get(stss_index) == Some(&(current_sample + key_off))) {
                    keyframe = true;
                    if stss_index + 1 < t.keyframes.len() {
                        stss_index += 1;
                    }
                } else if !t.stps.is_empty() && t.stps.get(stps_index) == Some(&(current_sample + key_off)) {
                    keyframe = true;
                    if stps_index + 1 < t.stps.len() {
                        stps_index += 1;
                    }
                }
                if t.keyframe_absent && t.stps.is_empty() && (is_audio || (i == 0 && j == 0)) {
                    keyframe = true;
                }
                let size = if t.stsz_sample_size > 0 { t.stsz_sample_size } else { t.sample_sizes.get(current_sample as usize).copied().unwrap_or(0) };
                if size > 0x3FFF_FFFF {
                    log::error!("Sample size {size} is too large");
                    break 'chunks;
                }
                let k = current_sample as usize;
                let tts = (k < tts_count).then(|| (offs.get(k).copied().unwrap_or(0), durs.get(k).copied().unwrap_or(0)));
                index.push(Sample { pos: offset, size, ts: current_dts, keyframe, discard: false, part: 0, tts });
                offset = offset.saturating_add(size as u64);
                stream_size += size as u64;
                current_dts = current_dts.saturating_add(durs.get(stts_index).copied().unwrap_or(0));
                current_sample += 1;
                if stts_index + 1 < tts_count {
                    stts_index += 1;
                }
            }
        }
        t.index = index;
        if bitrate_duration > 0 {
            t.bit_rate = (stream_size as u128 * 8 * t.time_scale as u128 / bitrate_duration as u128) as u64;
        } else {
            t.bit_rate = stsd.esds_bit_rate;
        }
    } else {
        // old uncompressed audio chunk demuxing (stts says one tick per sample)
        let mut index = Vec::new();
        let mut stsc_index = 0usize;
        let (spf, bpf) = (stsd.samples_per_frame, stsd.bytes_per_frame);
        for i in 0..t.chunk_offsets.len() {
            let mut offset = t.chunk_offsets[i];
            if stsc_index + 1 < t.stsc.len() && i as u32 + 1 == t.stsc[stsc_index + 1].0 {
                stsc_index += 1;
            }
            let Some(&(_, mut chunk_samples, _)) = t.stsc.get(stsc_index) else { break };
            while chunk_samples > 0 {
                if spf > 1 && bpf == 0 {
                    break;
                }
                let (samples, size) = if spf >= 160 {
                    (spf, bpf)
                } else if spf > 1 {
                    let s = ((1024 / spf) * spf).min(chunk_samples);
                    (s, (s / spf).saturating_mul(bpf))
                } else {
                    let s = chunk_samples.min(1024);
                    (s, s.saturating_mul(t.sample_size))
                };
                if samples == 0 || size > 0x3FFF_FFFF || index.len() as u64 >= file_size.min(1 << 26) {
                    break;
                }
                index.push(Sample { pos: offset, size, ts: current_dts, keyframe: true, discard: false, part: 0, tts: None });
                offset += size as u64;
                current_dts += samples as i64;
                chunk_samples -= samples.min(chunk_samples);
            }
        }
        t.index = index;
        t.has_stts = false;
        t.has_ctts = false;
        t.bit_rate = stsd.esds_bit_rate;
    }
    t.min_corrected_pts = 0;
    // mov_fix_index's arithmetic assumes sane values; damaged tables keep the plain index
    const SANE: i64 = 1 << 58;
    let sane = |v: i64| (-SANE..SANE).contains(&v);
    let tables_sane = t.elst.iter().all(|&(d, m)| sane(d) && sane(m)) && t.index.iter().all(|s| sane(s.ts) && s.tts.is_none_or(|(o, d)| sane(o) && sane(d))) && sane(t.time_scale);
    if !t.elst.is_empty() && !tables_sane {
        log::warn!("mp4: track {}: timestamps out of range, ignoring the edit list", t.track_id);
        t.edit_shift = Some(0);
    } else if !t.elst.is_empty() {
        t.stored_dts = t.index.iter().take(100).map(|s| s.ts).collect();
        fix_index(t, is_audio, audio_codec(&stsd) == Codec::Vorbis);
    }
    if t.handler == *b"vide" {
        durations_as_shown(t);
    }
}

/// `mov_update_sample_durations`: in a file whose pictures don't all last as long, each lasts
/// until the next one shown, not until the next one stored.
fn durations_as_shown(t: &mut Trak) {
    if !t.has_ctts || t.stts.len() < 2 || t.index.len() < 2 {
        return;
    }
    let pts = |s: &Sample| s.tts.and_then(|(o, _)| s.ts.checked_add(t.dts_shift.checked_add(o)?));
    let Some(mut shown) = t.index.iter().enumerate().map(|(i, s)| Some((pts(s)?, i))).collect::<Option<Vec<_>>>() else { return };
    shown.sort_unstable();
    let last = |w: &[(i64, usize)]| w[1].0.checked_sub(w[0].0).filter(|d| (1..=u32::MAX as i64).contains(d));
    let Some(lasts) = shown.windows(2).map(last).collect::<Option<Vec<_>>>() else { return };
    for (&(_, i), d) in shown.iter().zip(lasts) {
        if let Some(tts) = &mut t.index[i].tts {
            tts.1 = d;
        }
    }
}

/// `find_prev_closest_index`: the keyframe (or any sample) at or before `timestamp_pts`.
fn find_prev_closest(t: &Trak, old: &[Sample], tts_count: usize, timestamp_pts: i64, any: bool) -> Option<usize> {
    let ts = if t.dts_shift > 0 { timestamp_pts - t.dts_shift } else { timestamp_pts };
    let mut index = index_search(old, ts, any);
    if index >= 0 {
        let mut i = index as usize;
        while i > 0 && old[i].ts == old[i - 1].ts {
            if any || old[i - 1].keyframe {
                index = i as i64 - 1;
            }
            i -= 1;
        }
    }
    if t.has_ctts && index >= 0 {
        // walk back to a keyframe whose pts is at or before the target
        let mut tts_index = (index as usize).min(tts_count) as i64;
        while index >= 0 && tts_index >= 0 && (tts_index as usize) < tts_count {
            let s = &old[index as usize];
            let off = old[tts_index as usize].tts.map(|x| x.0).unwrap_or(0);
            if s.ts + off <= ts && s.keyframe {
                break;
            }
            index -= 1;
            tts_index -= 1;
        }
    }
    (index >= 0).then_some(index as usize)
}

/// `mov_fix_index`: rebuilds the index so it follows the edit list.
fn fix_index(t: &mut Trak, is_audio: bool, is_vorbis: bool) {
    let old = std::mem::take(&mut t.index);
    if old.is_empty() {
        return;
    }
    // the old time-to-sample list (1:1 with the old samples where present)
    let tts_old: Vec<(i64, i64)> = old.iter().map_while(|s| s.tts).collect();
    let tts_count = tts_old.len();
    let max_entries = old.len() as i64 * 16 + (1 << 16);
    let mut new: Vec<Sample> = Vec::with_capacity(old.len());
    let mut min_corrected_pts: i64 = -1;
    // the stored and the corrected time of the first picture shown
    let mut first_shown: Option<(i64, i64)> = None;
    let mut edited: Vec<Vec<(i64, i64)>> = Vec::new();
    let mut edit_list_dts_entry_end: i64 = 0;
    if t.dts_shift > 0 {
        edit_list_dts_entry_end -= t.dts_shift;
    }
    let start_dts = edit_list_dts_entry_end;
    let mut empty_sum: i64 = 0;
    let mut found_non_empty = false;
    let mut first_non_zero_audio_edit: i32 = -1;
    let mut tts_index_old = 0usize;
    let elst = t.elst.clone();
    'edits: for &(duration, media_time) in &elst {
        let mut edit_list_dts_counter = edit_list_dts_entry_end;
        edit_list_dts_entry_end = edit_list_dts_entry_end.saturating_add(duration);
        if edit_list_dts_entry_end == i64::MAX {
            break;
        }
        if media_time == -1 {
            if !found_non_empty {
                empty_sum = empty_sum.saturating_add(duration);
            }
            continue;
        }
        found_non_empty = true;
        edited.push(Vec::new());
        if is_audio {
            first_non_zero_audio_edit = if first_non_zero_audio_edit < 0 { 1 } else { 0 };
        }
        let mut search = media_time;
        if is_audio {
            search = search.saturating_sub(t.time_scale).max(old[0].ts);
        }
        let index = match find_prev_closest(t, &old, tts_count, search, false).or_else(|| find_prev_closest(t, &old, tts_count, search, true)) {
            Some(i) => {
                if t.has_ctts {
                    tts_index_old = i.min(tts_count);
                }
                i
            }
            None => {
                tts_index_old = 0;
                0
            }
        };
        let mut start_encountered = false;
        let mut found_keyframe_after_edit = false;
        let mut discarded: Vec<i64> = Vec::new();
        for k in index..old.len() {
            if new.len() as i64 >= max_entries {
                log::error!("Edit list expands the sample index beyond {max_entries} entries");
                break 'edits;
            }
            let cur = old[k];
            let frame_duration = if k + 1 < old.len() { old[k + 1].ts - cur.ts } else { duration };
            let mut discard = false;
            let mut curr_cts = cur.ts + t.dts_shift;
            let mut curr_ctts = 0;
            let mut tts = None;
            if tts_index_old < tts_count {
                curr_ctts = tts_old[tts_index_old].0;
                curr_cts += curr_ctts;
                tts = Some(tts_old[tts_index_old]);
                tts_index_old += 1;
            }
            if curr_cts < media_time || curr_cts >= duration + media_time {
                if is_audio && !is_vorbis && curr_cts < media_time && curr_cts + frame_duration > media_time && first_non_zero_audio_edit > 0 {
                    edit_list_dts_counter -= media_time - curr_cts;
                    if !start_encountered {
                        start_encountered = true;
                        fix_timestamps(&mut new, edit_list_dts_counter, &discarded);
                        discarded.clear();
                    }
                } else {
                    discard = true;
                    if !start_encountered {
                        discarded.push(frame_duration);
                    }
                }
            } else {
                let v = edit_list_dts_counter + curr_ctts + t.dts_shift;
                if first_shown.is_none_or(|(_, f)| v < f) {
                    first_shown = Some((curr_cts, v));
                }
                if let Some(e) = edited.last_mut() {
                    e.push((curr_cts, v));
                }
                min_corrected_pts = if min_corrected_pts < 0 { v } else { min_corrected_pts.min(v) };
                if !start_encountered {
                    start_encountered = true;
                    fix_timestamps(&mut new, edit_list_dts_counter, &discarded);
                    discarded.clear();
                }
            }
            new.push(Sample { ts: edit_list_dts_counter, discard, part: edited.len().saturating_sub(1) as u32, tts, ..cur });
            if start_encountered {
                edit_list_dts_counter = edit_list_dts_counter.saturating_add(frame_duration);
            }
            if curr_cts + frame_duration >= duration + media_time && (cur.keyframe || is_audio) {
                if t.has_ctts && !is_audio && !found_keyframe_after_edit {
                    found_keyframe_after_edit = true;
                    continue;
                }
                break;
            }
        }
    }
    min_corrected_pts = min_corrected_pts.saturating_sub(empty_sum);
    if !is_audio && min_corrected_pts > 0 {
        for s in &mut new {
            s.ts -= min_corrected_pts;
        }
    }
    t.min_corrected_pts = min_corrected_pts;
    let moved = if is_audio { 0 } else { min_corrected_pts.max(0) };
    t.edit_shift = first_shown.map(|(stored, v)| stored - (v - moved));
    edited.retain(|e| !e.is_empty());
    for (_, v) in edited.iter_mut().flatten() {
        *v -= moved;
    }
    t.edited = edited;
    t.start_time = Some(empty_sum);
    t.duration = t.duration.min(edit_list_dts_entry_end.saturating_sub(start_dts));
    t.index = new;
}

/// `fix_index_entry_timestamps`: re-times the discarded samples just before an edit's start
/// so timestamps keep increasing.
fn fix_timestamps(new: &mut [Sample], mut end_ts: i64, durations: &[i64]) {
    let end = new.len();
    for (i, d) in durations.iter().rev().enumerate() {
        end_ts = end_ts.saturating_sub(*d);
        if i < end {
            new[end - 1 - i].ts = end_ts;
        }
    }
}

/// Bounded big-endian reader.
struct Rd<'a> {
    d: &'a [u8],
    p: usize,
}

impl<'a> Rd<'a> {
    fn new(d: &'a [u8]) -> Self {
        Rd { d, p: 0 }
    }
    fn left(&self) -> usize {
        self.d.len() - self.p
    }
    fn rest(&self) -> &'a [u8] {
        &self.d[self.p..]
    }
    fn bytes(&mut self, n: usize) -> Result<&'a [u8]> {
        ensure!(n <= self.left(), "mp4: truncated box");
        let s = &self.d[self.p..self.p + n];
        self.p += n;
        Ok(s)
    }
    fn skip(&mut self, n: usize) -> Result<()> {
        self.bytes(n).map(|_| ())
    }
    fn u8(&mut self) -> Result<u8> {
        Ok(self.bytes(1)?[0])
    }
    fn u16(&mut self) -> Result<u16> {
        let b = self.bytes(2)?;
        Ok(u16::from_be_bytes([b[0], b[1]]))
    }
    fn u24(&mut self) -> Result<u32> {
        let b = self.bytes(3)?;
        Ok(u32::from_be_bytes([0, b[0], b[1], b[2]]))
    }
    fn u32(&mut self) -> Result<u32> {
        let b = self.bytes(4)?;
        Ok(u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
    }
    fn u64(&mut self) -> Result<u64> {
        let b = self.bytes(8)?;
        Ok(u64::from_be_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]))
    }
    fn fourcc(&mut self) -> Result<[u8; 4]> {
        let b = self.bytes(4)?;
        Ok([b[0], b[1], b[2], b[3]])
    }
}

/// The boxes in `d` as (type, body). A box running past its parent is cut at the parent's
/// end (as mov.c does); a size below the header is an error; a QuickTime zero terminator or
/// fewer than 8 trailing bytes end the list.
fn boxes(d: &[u8]) -> impl Iterator<Item = Result<([u8; 4], &[u8])>> {
    let mut p = 0usize;
    let mut done = false;
    std::iter::from_fn(move || {
        if done || p + 8 > d.len() {
            return None;
        }
        let size32 = u32::from_be_bytes([d[p], d[p + 1], d[p + 2], d[p + 3]]) as u64;
        let ty = [d[p + 4], d[p + 5], d[p + 6], d[p + 7]];
        let (size, hdr) = match size32 {
            1 => {
                if p + 16 > d.len() {
                    done = true;
                    return Some(Err(anyhow!("mp4: truncated box header")));
                }
                (u64::from_be_bytes([d[p + 8], d[p + 9], d[p + 10], d[p + 11], d[p + 12], d[p + 13], d[p + 14], d[p + 15]]), 16u64)
            }
            0 => {
                if ty == [0; 4] {
                    return None;
                }
                ((d.len() - p) as u64, 8)
            }
            s => (s, 8),
        };
        if size < hdr {
            done = true;
            return Some(Err(anyhow!("mp4: box '{}' runs past its parent", String::from_utf8_lossy(&ty).escape_debug())));
        }
        // mov_read_default: a child running past its parent is cut at the parent's end
        // (`a.size = FFMIN(a.size, atom.size - total_size)`), as in a truncated file
        let size = size.min((d.len() - p) as u64);
        let body = &d[p + hdr as usize..p + size as usize];
        p += size as usize;
        Some(Ok((ty, body)))
    })
}

#[cfg(test)]
pub(crate) mod tests {
    //! Checks against the reference ffmpeg (env `CAPTARE_REF_FFMPEG`, else `ffmpeg` on PATH);
    //! the inputs are made with it at test time.

    use super::*;
    use crate::mux::mp4::{Mp4Options, Mp4Writer};
    use std::path::PathBuf;
    use std::process::Command;

    /// The reference ffmpeg, or None (with a note) when there is none.
    pub(crate) fn ffmpeg() -> Option<PathBuf> {
        let exe = std::env::var_os("CAPTARE_REF_FFMPEG").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("ffmpeg"));
        match Command::new(&exe).arg("-version").output() {
            Ok(o) if o.status.success() => Some(exe),
            _ => {
                eprintln!("skipping: no reference ffmpeg (set CAPTARE_REF_FFMPEG or put ffmpeg on the PATH)");
                None
            }
        }
    }

    /// Runs ffmpeg with `args`, panicking with its messages when it fails; returns stdout.
    pub(crate) fn run(ff: &Path, args: &[&str]) -> String {
        let o = Command::new(ff).args(["-hide_banner", "-nostdin", "-y"]).args(args).output().expect("running ffmpeg");
        assert!(o.status.success(), "ffmpeg {args:?} failed: {}", String::from_utf8_lossy(&o.stderr));
        String::from_utf8_lossy(&o.stdout).into_owned()
    }

    /// Stderr of `ffmpeg -v error ...` (empty when the file decodes cleanly).
    pub(crate) fn errors(ff: &Path, args: &[&str]) -> String {
        let o = Command::new(ff).args(["-hide_banner", "-nostdin", "-v", "error"]).args(args).output().expect("running ffmpeg");
        String::from_utf8_lossy(&o.stderr).into_owned()
    }

    pub(crate) fn p(path: &Path) -> &str {
        path.to_str().unwrap()
    }

    /// A test input: video (and audio unless `-an` is in `extra`), 2 s.
    pub(crate) fn make_input(ff: &Path, out: &Path, video: &[&str], extra: &[&str]) {
        let mut args = vec!["-f", "lavfi", "-i", "testsrc=size=320x240:rate=30:duration=2", "-f", "lavfi", "-i", "sine=frequency=440:sample_rate=44100:duration=2"];
        args.extend_from_slice(video);
        args.extend_from_slice(&["-c:a", "aac", "-b:a", "96k"]);
        args.extend_from_slice(extra);
        args.push(p(out));
        run(ff, &args);
    }

    pub(crate) fn h264(ff: &Path, out: &Path, extra: &[&str]) {
        make_input(ff, out, &["-c:v", "libx264", "-preset", "veryfast", "-bf", "2", "-g", "30", "-pix_fmt", "yuv420p"], extra);
    }

    /// FFmpeg's framecrc checksum: Adler-32 started from 0.
    pub(crate) fn adler0(data: &[u8]) -> u32 {
        let (mut a, mut b) = (0u32, 0u32);
        for chunk in data.chunks(5552) {
            for &x in chunk {
                a += x as u32;
                b += a;
            }
            a %= 65521;
            b %= 65521;
        }
        (b << 16) | a
    }

    /// (stream, dts, pts, duration, size, adler) of every packet ffmpeg's demuxer returns.
    pub(crate) fn ffmpeg_packets(ff: &Path, input: &Path, seek: Option<&str>) -> Vec<(usize, i64, i64, i64, u32, u32)> {
        let mut args = vec!["-v", "error", "-copyts"];
        if let Some(s) = seek {
            args.extend_from_slice(&["-ss", s]);
        }
        args.extend_from_slice(&["-i", p(input), "-map", "0", "-c", "copy", "-copypriorss", "1", "-copyinkf", "-f", "framecrc", "-"]);
        run(ff, &args)
            .lines()
            .filter(|l| !l.starts_with('#') && !l.trim().is_empty())
            .map(|l| {
                let f: Vec<&str> = l.split(',').map(str::trim).collect();
                (f[0].parse().unwrap(), f[1].parse().unwrap(), f[2].parse().unwrap(), f[3].parse().unwrap(), f[4].parse().unwrap(), u32::from_str_radix(f[5].trim_start_matches("0x"), 16).unwrap())
            })
            .collect()
    }

    pub(crate) fn our_packets(r: &mut Mp4Reader<BufReader<File>>) -> Vec<(usize, i64, i64, i64, u32, u32)> {
        let mut v = Vec::new();
        while let Some(pk) = r.next_packet().unwrap() {
            v.push((pk.track, pk.dts, pk.pts, pk.duration, pk.data.len() as u32, adler0(&pk.data)));
        }
        v
    }

    /// The "Lavf<version>" string the reference ffmpeg writes as ©too.
    pub(crate) fn lavf_ident() -> Option<String> {
        let out = run(&ffmpeg()?, &["-version"]);
        let v = out.lines().find(|l| l.trim_start().starts_with("libavformat"))?.split('/').next()?.split_whitespace().skip(1).collect::<String>();
        Some(format!("Lavf{v}"))
    }

    /// Remuxes `src` to `dst` with this crate's reader and writer, carrying over what ffmpeg's
    /// `-c copy` carries over (and its ©too, which ffmpeg replaces with its own).
    pub(crate) fn remux(src: &Path, dst: &Path, faststart: bool) -> Result<()> {
        let mut r = Mp4Reader::open(src)?;
        let tracks = r.tracks().to_vec();
        let hevc_tag = tracks.iter().find(|t| t.codec == Codec::Hevc && t.codec_tag == "hev1").map(|_| *b"hev1").unwrap_or(*b"hvc1");
        let options = Mp4Options { faststart, hevc_tag, encoding_tool: lavf_ident(), creation_time: None, tracks: (0..tracks.len()).map(|i| r.mux_options(i)).collect() };
        let mut w = Mp4Writer::create(dst, &tracks, options)?;
        while let Some((pk, extra)) = r.next_packet_ext()? {
            w.write_packet_ext(pk, extra)?;
        }
        w.finish()?;
        Ok(())
    }

    /// Leaf boxes as (path, bytes), descending into the containers movenc writes.
    pub(crate) fn box_leaves(d: &[u8]) -> Vec<(String, Vec<u8>)> {
        fn walk(d: &[u8], path: &str, out: &mut Vec<(String, Vec<u8>)>) {
            for b in boxes(d) {
                let Ok((ty, body)) = b else {
                    out.push((format!("{path}/<bad>"), Vec::new()));
                    return;
                };
                let name = format!("{path}/{}", String::from_utf8_lossy(&ty));
                match &ty {
                    b"moov" | b"trak" | b"mdia" | b"minf" | b"stbl" | b"dinf" | b"edts" | b"udta" | b"ilst" | b"\xa9too" => walk(body, &name, out),
                    b"meta" if body.len() >= 4 => {
                        out.push((format!("{name}/<header>"), body[..4].to_vec()));
                        walk(&body[4..], &name, out)
                    }
                    b"stsd" if body.len() >= 16 => {
                        out.push((format!("{name}/<header>"), body[..8].to_vec()));
                        let e = &body[8..];
                        let fixed = if e.len() >= 8 && matches!(&e[4..8], b"avc1" | b"hvc1" | b"hev1") { 86 } else { 36 };
                        let entry = &e[..e.len().min(fixed)];
                        out.push((format!("{name}/{}", String::from_utf8_lossy(&e[4..8])), entry.to_vec()));
                        walk(&e[entry.len()..], &format!("{name}/{}", String::from_utf8_lossy(&e[4..8])), out);
                    }
                    b"mdat" => out.push((name, (body.len() as u64).to_be_bytes().to_vec())),
                    _ => out.push((name, body.to_vec())),
                }
            }
        }
        let mut out = Vec::new();
        walk(d, "", &mut out);
        out
    }

    /// Compares two files box by box; returns the differences (empty when identical).
    pub(crate) fn box_diff(ours: &[u8], theirs: &[u8]) -> Vec<String> {
        let (a, b) = (box_leaves(ours), box_leaves(theirs));
        let mut diffs = Vec::new();
        for i in 0..a.len().max(b.len()) {
            match (a.get(i), b.get(i)) {
                (Some(x), Some(y)) if x == y => {}
                (Some(x), Some(y)) if x.0 == y.0 => {
                    let at = x.1.iter().zip(&y.1).position(|(p, q)| p != q).unwrap_or(x.1.len().min(y.1.len()));
                    diffs.push(format!("{}: differs at byte {at} (sizes {} / {}): ours {:02x?} ffmpeg {:02x?}", x.0, x.1.len(), y.1.len(), &x.1[at.min(x.1.len())..(at + 16).min(x.1.len())], &y.1[at.min(y.1.len())..(at + 16).min(y.1.len())]))
                }
                (x, y) => diffs.push(format!("box {i}: ours {:?} ffmpeg {:?}", x.map(|v| &v.0), y.map(|v| &v.0))),
            }
        }
        if diffs.is_empty() && ours != theirs {
            diffs.push("boxes match but the files differ (media data)".into());
        }
        diffs
    }

    struct Case {
        name: &'static str,
        file: &'static str,
        make: fn(&Path, &Path, &Path),
        /// Whether the muxer takes its codecs (else only the demuxer is checked).
        remux: bool,
    }

    fn cases() -> Vec<Case> {
        vec![
            Case { name: "h264 + aac, B-frames", file: "plain.mp4", make: |ff, _, out| h264(ff, out, &[]), remux: true },
            Case { name: "h264 + aac, faststart", file: "fast.mp4", make: |ff, _, out| h264(ff, out, &["-movflags", "+faststart"]), remux: true },
            Case { name: "mov", file: "qt.mov", make: |ff, _, out| h264(ff, out, &[]), remux: true },
            Case { name: "30000/1001", file: "ntsc.mp4", make: |ff, _, out| h264(ff, out, &["-r", "30000/1001"]), remux: true },
            Case {
                name: "hevc hvc1",
                file: "hevc.mp4",
                make: |ff, _, out| make_input(ff, out, &["-c:v", "libx265", "-preset", "ultrafast", "-x265-params", "log-level=error:bframes=2", "-tag:v", "hvc1", "-pix_fmt", "yuv420p"], &[]),
                remux: true,
            },
            Case {
                name: "edit list cutting into a GOP",
                file: "cut.mp4",
                make: |ff, dir, out| {
                    let src = dir.join("cut-src.mp4");
                    h264(ff, &src, &[]);
                    run(ff, &["-ss", "0.5", "-i", p(&src), "-c", "copy", p(out)]);
                },
                remux: true,
            },
            Case {
                name: "empty edit (delayed audio)",
                file: "delay.mp4",
                make: |ff, dir, out| {
                    let src = dir.join("delay-src.mp4");
                    h264(ff, &src, &[]);
                    run(ff, &["-i", p(&src), "-itsoffset", "0.3", "-i", p(&src), "-map", "0:v", "-map", "1:a", "-c", "copy", p(out)]);
                },
                remux: true,
            },
            Case { name: "audio only (m4a)", file: "audio.m4a", make: |ff, _, out| _ = run(ff, &["-f", "lavfi", "-i", "sine=frequency=440:sample_rate=48000:duration=1.5", "-c:a", "aac", p(out)]), remux: true },
            Case { name: "3gp", file: "clip.3gp", make: |ff, _, out| h264(ff, out, &[]), remux: true },
            Case {
                name: "QuickTime without ftyp",
                file: "noftyp.mov",
                make: |ff, _, out| {
                    h264(ff, out, &[]);
                    let mut d = std::fs::read(out).unwrap();
                    assert_eq!(&d[4..8], b"ftyp");
                    d[4..8].copy_from_slice(b"free");
                    std::fs::write(out, d).unwrap();
                },
                remux: true,
            },
            Case { name: "MPEG-4 part 2 (Codec::Other)", file: "mp4v.mp4", make: |ff, _, out| make_input(ff, out, &["-c:v", "mpeg4", "-bf", "1"], &[]), remux: false },
        ]
    }

    #[test]
    fn mp4_demux_matches_ffmpeg() {
        let Some(ff) = ffmpeg() else { return };
        let dir = tempfile::tempdir().unwrap();
        for c in cases() {
            let input = dir.path().join(c.file);
            (c.make)(&ff, dir.path(), &input);
            let mut r = Mp4Reader::open(&input).unwrap();
            let ours = our_packets(&mut r);
            let theirs = ffmpeg_packets(&ff, &input, None);
            assert_eq!(ours.len(), theirs.len(), "{}: packet count", c.name);
            for (i, (a, b)) in ours.iter().zip(&theirs).enumerate() {
                assert_eq!(a, b, "{}: packet {i} (stream, dts, pts, duration, size, adler)", c.name);
            }
            // the duration ffmpeg prints, to its 10 ms
            let info = errors(&ff, &["-v", "info", "-i", p(&input)]);
            let shown = info.split("Duration: ").nth(1).map(|s| s[..11].to_string()).unwrap();
            let d = probe(&input).unwrap().duration.unwrap();
            let cs = (d * 100.0).round() as i64; // ffmpeg rounds the microseconds to centiseconds
            let ours_shown = format!("{:02}:{:02}:{:02}.{:02}", cs / 360000, cs / 6000 % 60, cs / 100 % 60, cs % 100);
            assert_eq!(ours_shown, shown, "{}: duration", c.name);
        }
    }

    #[test]
    fn mp4_track_info() {
        let Some(ff) = ffmpeg() else { return };
        let dir = tempfile::tempdir().unwrap();
        let input = dir.path().join("ntsc.mp4");
        h264(&ff, &input, &["-r", "30000/1001"]);
        let info = probe(&input).unwrap();
        assert_eq!(info.major_brand, "isom");
        assert_eq!(info.tracks.len(), 2);
        let v = &info.tracks[0];
        assert_eq!(v.codec, Codec::H264);
        assert_eq!(v.codec_tag, "avc1");
        assert_eq!(v.kind, TrackKind::Video { width: 320, height: 240, frame_rate: Some(Rational::new(30000, 1001)) });
        assert_eq!(v.time_base, Rational::new(1, 30000));
        assert_eq!(v.extradata[0], 1, "avcC");
        let a = &info.tracks[1];
        assert_eq!(a.codec, Codec::Aac);
        assert_eq!(a.kind, TrackKind::Audio { sample_rate: 44100, channels: 1 });
        assert_eq!(a.extradata[..2], [0x12, 0x08], "AudioSpecificConfig: AAC LC, 44.1 kHz, mono");
    }

    #[test]
    fn mp4_seek_matches_ffmpeg() {
        let Some(ff) = ffmpeg() else { return };
        let dir = tempfile::tempdir().unwrap();
        for (file, extra) in [("plain.mp4", &[][..]), ("ntsc.mp4", &["-r", "30000/1001"][..])] {
            let input = dir.path().join(file);
            h264(&ff, &input, extra);
            for t in ["0", "0.2", "0.99", "1.0", "1.1", "1.5", "1.98", "3"] {
                let mut r = Mp4Reader::open(&input).unwrap();
                r.seek(t.parse().unwrap()).unwrap();
                let ours = our_packets(&mut r);
                let theirs = ffmpeg_packets(&ff, &input, Some(t));
                assert_eq!(ours, theirs, "{file}: seek to {t}");
            }
        }
    }

    #[test]
    fn mp4_remux_matches_ffmpeg_copy() {
        let Some(ff) = ffmpeg() else { return };
        let dir = tempfile::tempdir().unwrap();
        let mut report = Vec::new();
        for c in cases().into_iter().filter(|c| c.remux) {
            let input = dir.path().join(c.file);
            (c.make)(&ff, dir.path(), &input);
            for faststart in [false, true] {
                let ours = dir.path().join(format!("ours-{faststart}-{}.mp4", c.file));
                let theirs = dir.path().join(format!("ffmpeg-{faststart}-{}.mp4", c.file));
                remux(&input, &ours, faststart).unwrap();
                let mut args = vec!["-i", p(&input), "-map", "0", "-c", "copy"];
                if faststart {
                    args.extend_from_slice(&["-movflags", "+faststart"]);
                }
                args.push(p(&theirs));
                run(&ff, &args);
                // decodes cleanly, to the same frames
                assert_eq!(errors(&ff, &["-i", p(&ours), "-f", "null", "-"]), "", "{}: ffmpeg complains about our file", c.name);
                let md5 = |f: &Path| run(&ff, &["-v", "error", "-i", p(f), "-map", "0", "-f", "framemd5", "-"]);
                assert_eq!(md5(&ours), md5(&theirs), "{} (faststart {faststart}): decoded frames differ", c.name);
                let (a, b) = (std::fs::read(&ours).unwrap(), std::fs::read(&theirs).unwrap());
                let diffs = box_diff(&a, &b);
                if !diffs.is_empty() {
                    report.push(format!("{} (faststart {faststart}):\n  {}", c.name, diffs.join("\n  ")));
                }
            }
        }
        assert!(report.is_empty(), "files differ from ffmpeg -c copy:\n{}", report.join("\n"));
    }

    #[test]
    fn mp4_damaged_files_give_errors() {
        let Some(ff) = ffmpeg() else { return };
        let dir = tempfile::tempdir().unwrap();
        let mut inputs = Vec::new();
        for (name, extra) in [("plain.mp4", &[][..]), ("fast.mp4", &["-movflags", "+faststart"][..]), ("frag.mp4", &["-movflags", "+frag_keyframe+empty_moov"][..])] {
            let f = dir.path().join(name);
            h264(&ff, &f, extra);
            inputs.push(std::fs::read(&f).unwrap());
        }
        let read_all = |data: Vec<u8>| -> Result<usize> {
            let mut r = Mp4Reader::new(std::io::Cursor::new(data))?;
            let mut n = 0;
            while r.next_packet()?.is_some() {
                n += 1;
            }
            let _ = r.seek(0.7);
            Ok(n)
        };
        for data in &inputs {
            let full = read_all(data.clone()).unwrap();
            assert!(full > 100);
            // truncated anywhere
            let step = (data.len() / 97).max(1);
            for cut in (0..data.len()).step_by(step) {
                let _ = read_all(data[..cut].to_vec());
            }
            // bytes overwritten in the headers (deterministic pseudo-random)
            let mut x = 0x2545_f491u32;
            for _ in 0..3000 {
                x ^= x << 13;
                x ^= x >> 17;
                x ^= x << 5;
                let mut d = data.clone();
                let moov = d.windows(4).position(|w| w == b"moov" || w == b"moof").unwrap_or(0);
                let span = d.len() - moov;
                for k in 0..4 {
                    let at = moov + (x.rotate_left(k * 8) as usize) % span;
                    d[at] = (x >> (k * 8)) as u8;
                }
                let _ = read_all(d);
            }
        }
        assert!(read_all(Vec::new()).is_err());
        assert!(read_all(b"garbage garbage garbage garbage".to_vec()).is_err());
        assert!(read_all((0..5000u32).map(|i| (i.wrapping_mul(2654435761) >> 13) as u8).collect()).is_err());
    }

    #[test]
    fn mp4_fragmented_input() {
        let Some(ff) = ffmpeg() else { return };
        let dir = tempfile::tempdir().unwrap();
        let input = dir.path().join("frag.mp4");
        h264(&ff, &input, &["-movflags", "+frag_keyframe+empty_moov+default_base_moof"]);
        let mut r = Mp4Reader::open(&input).unwrap();
        assert!(r.is_fragmented());
        // ffmpeg's framecrc muxer re-sorts packets by dts across streams; compare per stream
        let ours = our_packets(&mut r);
        let theirs = ffmpeg_packets(&ff, &input, None);
        for track in 0..2 {
            let a: Vec<_> = ours.iter().filter(|p| p.0 == track).collect();
            let b: Vec<_> = theirs.iter().filter(|p| p.0 == track).collect();
            assert!(!a.is_empty());
            assert_eq!(a, b, "track {track}");
        }
    }
}
