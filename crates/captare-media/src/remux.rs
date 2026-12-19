//! What Captare ran ffmpeg for when it only copied streams: probing a video (`ffmpeg -i`),
//! joining the parts of a paused recording (`-f concat ... -c copy`), cutting a time range
//! without re-encoding (`-ss S -to E -i in -map 0 -c copy -avoid_negative_ts make_zero`) and
//! checking that a recording plays (`-map 0:v:0 -c copy -frames:v 1 -f null`).
//!
//! Follows FFmpeg's fftools/ffmpeg_demux.c (`ifile_open`: the input seek, the dts heuristic and
//! the input ts offset; `ts_fixup`, `ist_dts_update`, `ts_discontinuity_detect`, the `-to`
//! streamcopy end), fftools/ffmpeg_mux.c (`of_streamcopy`, `mux_fixup_ts`), fftools/
//! ffmpeg_mux_init.c (`streamcopy_init`), fftools/ffmpeg_sched.c (`trailing_dts` /
//! `progressing_dts` for the progress time), fftools/ffmpeg.c (`print_report`),
//! libavformat/concatdec.c (file offsets, durations, the automatic h264_mp4toannexb),
//! libavformat/demux.c (`compute_pkt_fields`, `select_from_pts_buffer`,
//! `update_initial_timestamps` for start times, `update_stream_timings`), libavformat/mux.c
//! (`ff_interleave_packet_per_dts`, `handle_avoid_negative_ts`), libavformat/dump.c (the
//! summary values Captare read: `print_fps`, the duration, the display matrix rotation),
//! libavutil/mathematics.c (`av_rescale_delta`), libavutil/display.c
//! (`av_display_rotation_get`), libavcodec/bsf/h264_mp4toannexb.c, libavformat/avc.c
//! (`ff_isom_write_avcc`, `ff_nal_parse_units`), libavcodec/h264_ps.c and
//! libavcodec/hevc/ps.c (the reorder depth, FFmpeg's `has_b_frames`), and cmdutils.c
//! (`get_rotation`, for autorotate).
//!
//! Rust port of FFmpeg (LGPL-2.1-or-later), see NOTICE.
//!
//! Containers read: MP4 / MOV / M4V / 3GP and Matroska / WebM (crate::demux). Containers
//! written: MP4 (also for .mov / .m4v / .3gp names, see the notes on flavours) and Matroska /
//! WebM. Anything else (AVI, WMV / ASF, FLV, MPEG-TS, MPEG-PS...) cannot be cut or joined
//! here: [`can_copy`] says which files can.

use std::collections::VecDeque;
use std::fs::File;
use std::io::{BufReader, BufWriter};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{Context, Result, anyhow, bail, ensure};

use crate::demux::any::{Kind, sniff};
use crate::demux::mkv::MkvReader;
use crate::demux::mp4::Mp4Reader;
use crate::mux::mkv::{BlockExtra, MkvOptions, MkvTrackOptions, MkvWriter};
use crate::mux::mp4::{Mp4Flavor, Mp4Options, Mp4TrackOptions, Mp4Writer, PacketExtra};
use crate::types::{Codec, MAX_TIME, Rational, Round, Track, TrackKind, rescale_q, rescale_rnd};

pub(crate) const AV_TIME_BASE: i64 = 1_000_000;
pub(crate) const US: Rational = Rational::new(1, AV_TIME_BASE);
pub(crate) const MS: Rational = Rational::new(1, 1000);
/// libavformat's `MAX_REORDER_DELAY`.
const MAX_REORDER_DELAY: usize = 16;
/// `AV_NOPTS_VALUE`, inside the pts buffers only.
const NOPTS: i64 = i64::MIN;
/// mux.c's default `max_interleave_delta`.
const MAX_INTERLEAVE_DELTA: i64 = 10_000_000;
/// ffmpeg's default `-dts_error_threshold` (seconds).
pub(crate) const DTS_ERROR_THRESHOLD: i64 = 3600 * 30;
/// What `avformat_find_stream_info` reads at most to find start times (`probesize`, and
/// `max_analyze_duration` in microseconds).
const PROBE_BYTES: u64 = 5_000_000;
const PROBE_DURATION: i64 = 5 * AV_TIME_BASE;

// ---------------------------------------------------------------------------------------
// Public API
// ---------------------------------------------------------------------------------------

/// What Captare read from `ffmpeg -i`'s summary (crates/captare-tools/src/video.rs
/// `parse_summary`), computed the way ffmpeg computes and prints it.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ProbeInfo {
    /// The "Duration:" value as printed (rounded to 1/100 s); when the header has none, the
    /// end of the last packet, as `measure_duration` read it from `-progress`.
    pub duration_secs: f64,
    /// The first video stream's size, swapped when its display matrix turns it by ±90°
    /// (what the pictures look like after ffmpeg's autorotate).
    pub width: u32,
    pub height: u32,
    /// The first video stream's frame rate as ffmpeg prints it ("fps": `avg_frame_rate`,
    /// else "tbr": `r_frame_rate`), parsed back from the printed text; 0 when none.
    pub fps: f64,
    /// FFmpeg's codec name of the first video stream, else of the first audio stream.
    pub codec: String,
    pub has_audio: bool,
    /// The first video stream's display matrix rotation in degrees, as ffmpeg prints it
    /// ("displaymatrix: rotation of -90.00 degrees": counter-clockwise, `av_display_rotation_get`);
    /// 0 when there is none.
    pub rotation: f64,
    /// Whether the duration came from the header (false: measured by reading the packets).
    pub header_duration: bool,
}

impl ProbeInfo {
    /// How ffmpeg's autorotate turns the decoded pictures, clockwise in degrees: 0, 90, 180
    /// or 270 (cmdutils.c `get_rotation`; 90 = `transpose=clock`, 180 = `hflip,vflip`,
    /// 270 = `transpose=cclock`). Other angles round to the nearest of these as ffmpeg's
    /// filter choice does (it only handles multiples of 90 and warns otherwise).
    pub fn autorotate_degrees(&self) -> u32 {
        autorotate_from(self.rotation)
    }
}

/// Containers [`trim`] and [`join`] read (by content) and write (by file extension).
pub fn can_copy(path: &Path) -> bool {
    matches!(sniff(path), Kind::Mp4 | Kind::Matroska) && out_kind(path).is_ok()
}

/// File extensions that cannot be cut or joined without FFmpeg: their demuxers are not part
/// of captare-media.
pub const NOT_COPYABLE: &[&str] = &["avi", "wmv", "asf", "flv", "ts", "m2ts", "mts", "mpg", "mpeg", "vob", "ogv", "gif"];

/// `ffmpeg -i path`: the values Captare's probe read from the summary. Reads the headers,
/// and all the packets only when the header has no duration (a browser recording).
pub fn probe(path: &Path) -> Result<ProbeInfo> {
    let input = Input::open(path).with_context(|| format!("probing {}", path.display()))?;
    let streams = input.streams.clone();
    let mut info = ProbeInfo::default();
    let first_video = streams.iter().find(|s| s.track.is_video());
    let first_audio = streams.iter().find(|s| s.track.is_audio());
    if first_video.is_none() && first_audio.is_none() {
        bail!("{}: no audio or video stream", path.display());
    }
    if let Some(v) = first_video {
        info.codec = codec_name(&v.track).to_string();
        if let TrackKind::Video { width, height, .. } = v.track.kind {
            (info.width, info.height) = (width, height);
        }
        let printed = |r: Option<Rational>| r.filter(|r| r.num != 0 && r.den != 0).map(|r| parse_printed(&print_fps(r.as_f64())));
        info.fps = match printed(v.avg_frame_rate) {
            Some(f) => f,
            None => printed(v.r_frame_rate).unwrap_or(0.0),
        };
        if let Some(m) = v.matrix {
            let deg = display_rotation_get(&m);
            let shown: f64 = format!("{deg:.2}").parse().unwrap_or(0.0);
            info.rotation = if shown.is_finite() { shown } else { 0.0 };
            if (shown.abs() % 180.0 - 90.0).abs() < 1.0 {
                (info.width, info.height) = (info.height, info.width);
            }
        }
    } else if let Some(a) = first_audio {
        info.codec = codec_name(&a.track).to_string();
    }
    info.has_audio = first_audio.is_some();
    if let Some(d) = input.duration_us {
        // dump.c: rounded to 1/100 s when printed
        let d = d + if d <= i64::MAX - 5000 { 5000 } else { 0 };
        let (secs, us) = (d / AV_TIME_BASE, d % AV_TIME_BASE);
        info.duration_secs = (secs / 3600) as f64 * 3600.0 + ((secs / 60) % 60) as f64 * 60.0 + (secs % 60) as f64 + ((100 * us) / AV_TIME_BASE) as f64 / 100.0;
        info.header_duration = true;
    }
    if info.duration_secs <= 0.0 {
        info.header_duration = false;
        match measure_duration(input) {
            Ok(Some(d)) => info.duration_secs = d,
            Ok(None) => log::debug!("{}: the duration can't be measured", path.display()),
            Err(e) => log::debug!("{}: the duration can't be measured: {e:#}", path.display()),
        }
    }
    Ok(info)
}

/// The parts of one recording (same codecs and parameters) joined into `output` without
/// re-encoding: `ffmpeg -f concat -safe 0 -i list -c copy [-movflags +faststart] output`.
/// The container is chosen by `output`'s extension (.mp4 gets faststart, as Captare asked).
/// `output` is written directly; it must not be one of the parts.
pub fn join(parts: &[PathBuf], output: &Path, cancel: &AtomicBool) -> Result<()> {
    join_with(parts, output, cancel, &|_| {}, &CopyOptions::default())
}

/// [`join`] with a progress callback (0..1, by time against the parts' total duration).
pub fn join_with_progress(parts: &[PathBuf], output: &Path, cancel: &AtomicBool, progress: &dyn Fn(f32)) -> Result<()> {
    join_with(parts, output, cancel, progress, &CopyOptions::default())
}

/// The range `start..end` (seconds) of `input` copied into `output` without re-encoding:
/// `ffmpeg -ss S -to E -i input -map 0 -c copy -avoid_negative_ts make_zero -y output`, with
/// S and E rounded to milliseconds as Captare printed them. Cuts start at the keyframe at or
/// before `start`, as with ffmpeg. The container is chosen by `output`'s extension.
pub fn trim(input: &Path, output: &Path, start: f64, end: f64, cancel: &AtomicBool) -> Result<()> {
    trim_with(input, output, start, end, cancel, &|_| {}, &CopyOptions::default())
}

/// [`trim`] with a progress callback (0..1, by time within the range).
pub fn trim_with_progress(input: &Path, output: &Path, start: f64, end: f64, cancel: &AtomicBool, progress: &dyn Fn(f32)) -> Result<()> {
    trim_with(input, output, start, end, cancel, progress, &CopyOptions::default())
}

/// Whether `path` opens and has a video stream: the verdict of
/// `ffmpeg -i path -map 0:v:0 -c copy -frames:v 1 -f null -` (record/finish.rs `playable`).
/// As with ffmpeg, errors reading packets after a good header do not count (ffmpeg ends
/// the input there and exits successfully); a missing or broken header, or no video
/// stream, does. `Err` carries what ffmpeg's message said.
pub fn playable(path: &Path) -> Result<()> {
    let input = Input::open(path).with_context(|| format!("{}: Invalid data found when processing input", path.display()))?;
    if !input.streams.iter().any(|s| s.track.is_video()) {
        bail!("{}: Stream map '0:v:0' matches no streams", path.display());
    }
    Ok(())
}

/// What record/finish.rs `log_contents` logged: the duration, one line per stream and the
/// number of video frames `-map 0:v:0 -c copy -f null` copies.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Contents {
    pub duration_secs: Option<f64>,
    pub streams: Vec<String>,
    /// None when not counted.
    pub video_frames: Option<u64>,
}

/// Summary of `path` for the log; with `count_frames`, the video packets are read through.
pub fn contents(path: &Path, count_frames: bool, cancel: &AtomicBool) -> Result<Contents> {
    let mut input = Input::open(path)?;
    let mut c = Contents { duration_secs: input.duration_us.map(|d| d as f64 / AV_TIME_BASE as f64), ..Contents::default() };
    for (i, s) in input.streams.iter().enumerate() {
        let what = match s.track.kind {
            TrackKind::Video { width, height, .. } => {
                let fps = s.avg_frame_rate.map(|r| format!(", {}", print_fps(r.as_f64()))).unwrap_or_default();
                format!("Video: {}, {width}x{height}{fps}", codec_name(&s.track))
            }
            TrackKind::Audio { sample_rate, channels } => format!("Audio: {}, {sample_rate} Hz, {channels} ch", codec_name(&s.track)),
            TrackKind::Other => format!("Data: {}", s.track.codec_tag),
        };
        c.streams.push(format!("Stream #0:{i}: {what}"));
    }
    if count_frames && let Some(v) = input.streams.iter().position(|s| s.track.is_video()) {
        let mut n = 0u64;
        let mut started = false;
        loop {
            if cancel.load(Ordering::Relaxed) {
                bail!("cancelled");
            }
            match input.read() {
                Ok(Some(p)) if p.stream == v => {
                    started |= p.key;
                    n += started as u64;
                }
                Ok(Some(_)) => {}
                Ok(None) | Err(_) => break,
            }
        }
        c.video_frames = Some(n);
    }
    Ok(c)
}

/// Settings tests use to compare with `ffmpeg -fflags +bitexact`.
#[derive(Debug, Clone, Default)]
pub(crate) struct CopyOptions {
    /// `-fflags +bitexact`: MP4 without the ©too tag, Matroska with FFmpeg's "Lavf" app
    /// strings and fixed UIDs.
    pub bitexact: bool,
}

// ---------------------------------------------------------------------------------------
// Input: a demuxer plus what libavformat adds on top of it
// ---------------------------------------------------------------------------------------

enum Reader {
    Mp4(Box<Mp4Reader<BufReader<File>>>),
    Mkv(Box<MkvReader<BufReader<File>>>),
}

/// One packet with what FFmpeg keeps beside it.
#[derive(Debug, Clone)]
pub(crate) struct Pkt {
    pub(crate) stream: usize,
    pub(crate) pts: Option<i64>,
    pub(crate) dts: Option<i64>,
    pub(crate) duration: i64,
    pub(crate) key: bool,
    pub(crate) data: Vec<u8>,
    /// MP4 side data (discard padding, disposable).
    pub(crate) mp4x: PacketExtra,
    /// Matroska DiscardPadding, in samples.
    pub(crate) mkv_discard: i64,
}

/// A stream as the rest of the pipeline sees it (`AVStream` + `AVCodecParameters`).
#[derive(Debug, Clone)]
pub(crate) struct StreamInfo {
    pub(crate) track: Track,
    /// `codecpar->video_delay` (the decoder's `has_b_frames`).
    pub(crate) video_delay: usize,
    pub(crate) avg_frame_rate: Option<Rational>,
    pub(crate) r_frame_rate: Option<Rational>,
    /// Display matrix side data.
    pub(crate) matrix: Option<[i32; 9]>,
    /// `st->start_time`, in the stream's time base.
    pub(crate) start_time: Option<i64>,
    /// `codecpar->frame_size` (audio).
    pub(crate) frame_size: i64,
}

impl StreamInfo {
    pub(crate) fn tb(&self) -> Rational {
        self.track.time_base
    }

    pub(crate) fn sample_rate(&self) -> i64 {
        match self.track.kind {
            TrackKind::Audio { sample_rate, .. } => sample_rate as i64,
            _ => 0,
        }
    }
}

/// An opened input file (`AVFormatContext` after `avformat_find_stream_info`).
pub(crate) struct Input {
    reader: Reader,
    pub(crate) streams: Vec<StreamInfo>,
    /// `ic->start_time`, µs.
    pub(crate) start_us: Option<i64>,
    /// `ic->duration`, µs.
    pub(crate) duration_us: Option<i64>,
    /// compute_pkt_fields state per stream (Matroska only: MP4 has dts already).
    lavf: Vec<LavfTs>,
    pub(crate) mp4_mux: Vec<Mp4TrackOptions>,
    pub(crate) mkv_opts: Option<(MkvOptions, bool)>,
    pub(crate) creation_time: Option<u64>,
    /// After a read error, nothing more is read (ffmpeg ends the input there).
    failed: bool,
}

impl Input {
    pub(crate) fn open(path: &Path) -> Result<Input> {
        match sniff(path) {
            Kind::Mp4 => {
                let r = Mp4Reader::open(path)?;
                let mut streams = Vec::new();
                for (i, t) in r.tracks().iter().enumerate() {
                    streams.push(StreamInfo {
                        track: t.clone(),
                        video_delay: video_delay(t),
                        avg_frame_rate: frame_rate(t),
                        r_frame_rate: frame_rate(t),
                        matrix: r.display_matrix(i).filter(|_| t.is_video()),
                        start_time: r.start_time(i),
                        frame_size: audio_frame_size(t),
                    });
                }
                let duration_us = r.duration().map(|d| ((d * AV_TIME_BASE as f64).round() as i64).min(MAX_TIME));
                let mp4_mux = (0..streams.len()).map(|i| r.mux_options(i)).collect();
                let creation_time = r.creation_time();
                let n = streams.len();
                let mut input = Input {
                    reader: Reader::Mp4(Box::new(r)),
                    streams,
                    start_us: None,
                    duration_us,
                    lavf: Vec::new(),
                    mp4_mux,
                    mkv_opts: None,
                    creation_time,
                    failed: false,
                };
                input.lavf = (0..n).map(|i| LavfTs::new(&input.streams[i])).collect();
                input.start_us = format_start(&input.streams);
                Ok(input)
            }
            Kind::Matroska => {
                let r = MkvReader::open(path)?;
                let mut streams: Vec<StreamInfo> = r
                    .tracks()
                    .iter()
                    .enumerate()
                    .map(|(i, t)| StreamInfo {
                        track: t.clone(),
                        video_delay: video_delay(t),
                        avg_frame_rate: frame_rate(t),
                        r_frame_rate: frame_rate(t).filter(|f| f.num < f.den * 1000),
                        matrix: r.display_matrix(i).filter(|_| t.is_video()),
                        start_time: None,
                        frame_size: audio_frame_size(t),
                    })
                    .collect();
                let paddings: Vec<i64> = r.track_info().iter().map(|i| i.initial_padding).collect();
                let duration_us = r.duration_us().map(|d| d.min(MAX_TIME));
                let mkv_opts = Some((r.writer_options(r.is_webm(), "Lavf"), r.is_webm()));
                // find_stream_info: start times from the first packets (update_initial_timestamps:
                // the first pts, plus the skip samples (CodecDelay) for sound)
                {
                    let mut scan = MkvReader::open(path)?;
                    let mut first: Vec<Option<i64>> = vec![None; streams.len()];
                    let mut bytes = 0u64;
                    let mut lo = i64::MAX;
                    let mut hi = i64::MIN;
                    while first.iter().zip(&streams).any(|(f, s)| f.is_none() && !matches!(s.track.kind, TrackKind::Other)) {
                        let Ok(Some(p)) = scan.read_packet() else { break };
                        bytes += p.data.len() as u64;
                        let Some(s) = streams.get(p.track) else { continue };
                        let t = rescale_q(p.pts, s.tb(), US);
                        lo = lo.min(t);
                        hi = hi.max(t);
                        if first[p.track].is_none() {
                            first[p.track] = Some(p.pts);
                        }
                        if bytes > PROBE_BYTES || hi.saturating_sub(lo) > PROBE_DURATION {
                            break;
                        }
                    }
                    for (i, s) in streams.iter_mut().enumerate() {
                        s.start_time = first[i].map(|pts| {
                            let sr = s.sample_rate();
                            if s.track.is_audio() && sr > 0 && paddings[i] > 0 {
                                pts.saturating_add(rescale_q(paddings[i], Rational::new(1, sr), s.tb()))
                            } else {
                                pts
                            }
                        });
                    }
                }
                let n = streams.len();
                let start_us = format_start(&streams);
                let mut input = Input {
                    reader: Reader::Mkv(Box::new(r)),
                    streams,
                    start_us,
                    duration_us,
                    lavf: Vec::new(),
                    mp4_mux: vec![Mp4TrackOptions::default(); n],
                    mkv_opts,
                    creation_time: None,
                    failed: false,
                };
                input.lavf = (0..n).map(|i| LavfTs::new(&input.streams[i])).collect();
                Ok(input)
            }
            Kind::Other => bail!("{}: not an MP4, MOV, MKV or WebM file (Invalid data found when processing input)", path.display()),
        }
    }

    pub(crate) fn is_mkv(&self) -> bool {
        matches!(self.reader, Reader::Mkv(_))
    }

    /// `av_read_frame`: the demuxer's next packet with libavformat's timestamp filling.
    pub(crate) fn read(&mut self) -> Result<Option<Pkt>> {
        if self.failed {
            return Ok(None);
        }
        let r = self.read_raw();
        if r.is_err() {
            self.failed = true;
        }
        let Some(mut p) = r? else { return Ok(None) };
        let sane = |t: i64| t.clamp(-MAX_TIME, MAX_TIME);
        (p.pts, p.dts, p.duration) = (p.pts.map(sane), p.dts.map(sane), sane(p.duration));
        if let Some(st) = self.lavf.get_mut(p.stream) {
            if matches!(self.reader, Reader::Mkv(_)) {
                // Matroska has presentation times only: libavformat derives the dts
                st.compute(&mut p);
            }
        } else {
            return Ok(None);
        }
        Ok(Some(p))
    }

    fn read_raw(&mut self) -> Result<Option<Pkt>> {
        Ok(match &mut self.reader {
            Reader::Mp4(r) => r.next_packet_ext()?.map(|(p, x)| Pkt {
                stream: p.track,
                pts: Some(p.pts),
                dts: Some(p.dts),
                duration: p.duration,
                key: p.keyframe,
                mkv_discard: x.discard_padding.unwrap_or(0) as i64,
                mp4x: x,
                data: p.data,
            }),
            Reader::Mkv(r) => r.read_packet_with()?.map(|(p, x)| Pkt {
                stream: p.track,
                pts: Some(p.pts),
                dts: None,
                duration: p.duration,
                key: p.keyframe,
                mp4x: PacketExtra { discard_padding: (x.discard_padding > 0).then(|| x.discard_padding.min(u32::MAX as i64) as u32), ..PacketExtra::default() },
                mkv_discard: x.discard_padding,
                data: p.data,
            }),
        })
    }

    /// `avformat_seek_file(ic, -1, INT64_MIN, ts, ts, 0)` (`ts` in µs): the default stream to
    /// its keyframe at or before `ts`, and `ff_read_frame_flush`.
    fn seek(&mut self, ts_us: i64) -> Result<()> {
        let secs = ts_us as f64 / AV_TIME_BASE as f64;
        match &mut self.reader {
            Reader::Mp4(r) => r.seek(secs)?,
            Reader::Mkv(r) => r.seek(secs)?,
        }
        for (st, s) in self.lavf.iter_mut().zip(&self.streams) {
            *st = LavfTs::new(s);
        }
        Ok(())
    }
}

/// `update_stream_timings`: the earliest start of the audio and video streams, in µs.
fn format_start(streams: &[StreamInfo]) -> Option<i64> {
    streams
        .iter()
        .filter(|s| !matches!(s.track.kind, TrackKind::Other) || s.start_time.is_some())
        .filter_map(|s| Some(rescale_q(s.start_time?, s.tb(), US)))
        .min()
}

/// The parts of `compute_pkt_fields` (demux.c) that touch stream-copied MP4 and Matroska
/// packets: the dts of reordered H.264 / HEVC from the pts buffer, dts = pts for the
/// other codecs, the dts order check.
#[derive(Debug, Clone)]
pub(crate) struct LavfTs {
    is_video: bool,
    onein_oneout: bool,
    delay: usize,
    pts_buffer: [i64; MAX_REORDER_DELAY + 1],
    reorder_error: [i64; MAX_REORDER_DELAY + 1],
    reorder_error_count: [u8; MAX_REORDER_DELAY + 1],
    last_dts_for_order_check: Option<i64>,
    dts_ordered: i32,
    dts_misordered: i32,
}

impl LavfTs {
    fn new(s: &StreamInfo) -> LavfTs {
        LavfTs {
            is_video: s.track.is_video(),
            onein_oneout: !matches!(s.track.codec, Codec::H264 | Codec::Hevc),
            delay: if s.track.is_video() { s.video_delay } else { 0 },
            pts_buffer: [NOPTS; MAX_REORDER_DELAY + 1],
            reorder_error: [0; MAX_REORDER_DELAY + 1],
            reorder_error_count: [0; MAX_REORDER_DELAY + 1],
            last_dts_for_order_check: None,
            dts_ordered: 0,
            dts_misordered: 0,
        }
    }

    /// `compute_pkt_fields` for a packet whose duration is known.
    fn compute(&mut self, p: &mut Pkt) {
        if self.is_video
            && let Some(dts) = p.dts
        {
            if Some(dts) == p.pts
                && let Some(last) = self.last_dts_for_order_check
            {
                if last <= dts {
                    self.dts_ordered += 1;
                } else {
                    self.dts_misordered += 1;
                }
                if self.dts_ordered + self.dts_misordered > 250 {
                    self.dts_ordered >>= 1;
                    self.dts_misordered >>= 1;
                }
            }
            self.last_dts_for_order_check = Some(dts);
            if self.dts_ordered < 8 * self.dts_misordered && Some(dts) == p.pts {
                p.dts = None;
            }
        }
        let delay = self.delay;
        if delay == 0 && self.onein_oneout {
            let delayed = matches!((p.pts, p.dts), (Some(a), Some(b)) if a > b);
            if !delayed && (p.pts.is_some() || p.dts.is_some() || p.duration > 0) {
                if p.pts.is_none() {
                    p.pts = p.dts;
                }
                p.dts = p.pts;
            }
        }
        if let Some(pts) = p.pts
            && delay <= MAX_REORDER_DELAY
        {
            self.pts_buffer[0] = pts;
            let mut i = 0;
            while i < delay && self.pts_buffer[i] > self.pts_buffer[i + 1] {
                self.pts_buffer.swap(i, i + 1);
                i += 1;
            }
            p.dts = self.select(p.dts);
        }
    }

    /// `select_from_pts_buffer`.
    fn select(&mut self, dts: Option<i64>) -> Option<i64> {
        let mut dts = dts.unwrap_or(NOPTS);
        if !self.onein_oneout {
            if dts == NOPTS {
                let mut best = i64::MAX;
                for i in 0..self.delay {
                    if self.reorder_error_count[i] > 0 {
                        let score = self.reorder_error[i] / self.reorder_error_count[i] as i64;
                        if score < best {
                            best = score;
                            dts = self.pts_buffer[i];
                        }
                    }
                }
            } else {
                for i in 0..self.delay {
                    if self.pts_buffer[i] != NOPTS {
                        let a = self.pts_buffer[i];
                        let mut diff = if a < dts { (dts as u64).wrapping_sub(a as u64) } else { (a as u64).wrapping_sub(dts as u64) };
                        if diff > (i64::MAX - self.reorder_error[i]) as u64 {
                            diff = i64::MAX as u64;
                        } else {
                            diff += self.reorder_error[i] as u64;
                        }
                        self.reorder_error[i] = diff as i64;
                        self.reorder_error_count[i] = self.reorder_error_count[i].wrapping_add(1);
                        if self.reorder_error_count[i] > 250 {
                            self.reorder_error[i] >>= 1;
                            self.reorder_error_count[i] >>= 1;
                        }
                    }
                }
            }
        }
        if dts == NOPTS {
            dts = self.pts_buffer[0];
        }
        (dts != NOPTS).then_some(dts)
    }
}

// ---------------------------------------------------------------------------------------
// Sources: one file, or the concat demuxer over several
// ---------------------------------------------------------------------------------------

/// What the ffmpeg command line reads from: `AVFormatContext` of the input.
trait Source {
    fn streams(&self) -> &[StreamInfo];
    fn start_us(&self) -> Option<i64>;
    fn next(&mut self) -> Result<Option<Pkt>>;
    /// Whether the format sets `AVFMT_SEEK_TO_PTS` (mov) or not (Matroska).
    fn seeks_to_pts(&self) -> bool;
}

impl Source for Input {
    fn streams(&self) -> &[StreamInfo] {
        &self.streams
    }

    fn start_us(&self) -> Option<i64> {
        self.start_us
    }

    fn next(&mut self) -> Result<Option<Pkt>> {
        self.read()
    }

    fn seeks_to_pts(&self) -> bool {
        !self.is_mkv()
    }
}

/// concatdec.c over `parts`, with `auto_convert` (h264_mp4toannexb for H.264 in avcC form)
/// and the libavformat layer above it (a second `compute_pkt_fields` on its own streams).
struct Concat {
    parts: Vec<PathBuf>,
    cur: usize,
    input: Input,
    streams: Vec<StreamInfo>,
    outer: Vec<LavfTs>,
    /// This file's place on the joined timeline and its own start (µs).
    file_start: i64,
    file_start_time: i64,
    file_duration: Option<i64>,
    /// `next_dts` for files without a duration, µs.
    next_dts: Option<i64>,
    bsf: Vec<Option<AnnexB>>,
    /// The parts' total duration, µs (for progress).
    total_us: Option<i64>,
    start_us: Option<i64>,
    pending: VecDeque<Pkt>,
}

impl Concat {
    fn open(parts: &[PathBuf]) -> Result<Concat> {
        ensure!(!parts.is_empty(), "no part was recorded");
        let input = Input::open(&parts[0]).with_context(|| format!("Impossible to open '{}'", parts[0].display()))?;
        let mut streams = input.streams.clone();
        let mut bsf = Vec::new();
        for s in &mut streams {
            let b = AnnexB::new(&s.track);
            if let Some(b) = &b {
                // the outer stream's extradata is the filter's Annex B output, which the muxers
                // turn into avcC again (ff_isom_write_avcc)
                s.track.extradata = b.avcc.clone();
            }
            bsf.push(b);
            s.start_time = None;
        }
        let outer = streams.iter().map(LavfTs::new).collect();
        let mut c = Concat {
            parts: parts.to_vec(),
            cur: 0,
            file_start: 0,
            file_start_time: input.start_us.unwrap_or(0),
            file_duration: input.duration_us.filter(|&d| d > 0),
            input,
            streams,
            outer,
            next_dts: None,
            bsf,
            total_us: None,
            start_us: None,
            pending: VecDeque::new(),
        };
        // concat_read_header: the total duration when every file's is known (only used here
        // for progress)
        let mut total = c.file_duration;
        for p in &parts[1..] {
            total = match (total, Input::open(p).ok().and_then(|i| i.duration_us)) {
                (Some(t), Some(d)) if d > 0 => Some(t.saturating_add(d)),
                _ => None,
            };
        }
        c.total_us = total;
        // avformat_find_stream_info on the concat context: each stream's start time is its
        // first packet's pts (no skip samples on these streams), unless that is a picture an
        // edit list hides: then it has none (update_initial_timestamps)
        let mut first: Vec<Option<Option<i64>>> = vec![None; c.streams.len()];
        let mut bytes = 0u64;
        while first.iter().any(|f| f.is_none()) && bytes <= PROBE_BYTES && c.pending.len() < 5000 {
            let Some(p) = c.read_one()? else { break };
            bytes += p.data.len() as u64;
            if first[p.stream].is_none() {
                first[p.stream] = Some(p.pts.filter(|_| !p.mp4x.hidden || c.streams[p.stream].track.is_audio()));
            }
            c.pending.push_back(p);
        }
        for (s, f) in c.streams.iter_mut().zip(first) {
            s.start_time = f.flatten();
        }
        c.start_us = format_start(&c.streams);
        Ok(c)
    }

    /// `concat_read_packet` + `compute_pkt_fields` of the concat context.
    fn read_one(&mut self) -> Result<Option<Pkt>> {
        loop {
            let Some(mut p) = self.input.read()? else {
                // open_next_file
                let d = self.file_duration.or_else(|| self.next_dts.map(|n| n.saturating_sub(self.file_start_time)));
                let Some(d) = d else { bail!("the duration of '{}' is unknown", self.parts[self.cur].display()) };
                if self.cur + 1 >= self.parts.len() {
                    return Ok(None);
                }
                self.cur += 1;
                let path = &self.parts[self.cur];
                self.input = Input::open(path).with_context(|| format!("Impossible to open '{}'", path.display()))?;
                self.file_start = self.file_start.saturating_add(d);
                self.file_start_time = self.input.start_us.unwrap_or(0);
                self.file_duration = self.input.duration_us.filter(|&d| d > 0);
                self.next_dts = None;
                for (i, b) in self.bsf.iter_mut().enumerate() {
                    if let Some(t) = self.input.streams.get(i) {
                        *b = AnnexB::new(&t.track);
                    }
                }
                continue;
            };
            if p.stream >= self.streams.len() {
                continue; // a stream the first file did not have: not mapped
            }
            let inner = &self.input.streams[p.stream];
            if let Some(b) = &mut self.bsf[p.stream] {
                p.data = b.filter(&p.data)?;
            }
            let delta = rescale_q(self.file_start.saturating_sub(self.file_start_time), US, inner.tb());
            p.pts = p.pts.map(|t| t.saturating_add(delta));
            p.dts = p.dts.map(|t| t.saturating_add(delta));
            if self.file_duration.is_none() {
                let end = p.dts.or(p.pts).map(|d| rescale_q(d.saturating_add(p.duration), inner.tb(), US));
                if let Some(e) = end {
                    self.next_dts = Some(self.next_dts.map_or(e, |n| n.max(e)));
                }
            }
            self.outer[p.stream].compute(&mut p);
            return Ok(Some(p));
        }
    }
}

impl Source for Concat {
    fn streams(&self) -> &[StreamInfo] {
        &self.streams
    }

    fn start_us(&self) -> Option<i64> {
        self.start_us
    }

    fn next(&mut self) -> Result<Option<Pkt>> {
        if let Some(p) = self.pending.pop_front() {
            return Ok(Some(p));
        }
        self.read_one()
    }

    fn seeks_to_pts(&self) -> bool {
        false
    }
}

/// libavcodec/bsf/h264_mp4toannexb.c, with the Annex B output turned back into 4-byte
/// length prefixes as movenc / matroskaenc do (`ff_nal_parse_units`): the net effect is the
/// packet's NAL units with the avcC SPS / PPS inserted before IDR pictures that lack them.
#[derive(Debug, Clone)]
struct AnnexB {
    length_size: usize,
    sps: Vec<Vec<u8>>,
    pps: Vec<Vec<u8>>,
    new_idr: bool,
    idr_sps_seen: bool,
    idr_pps_seen: bool,
    /// `ff_isom_write_avcc` of the filter's extradata.
    avcc: Vec<u8>,
}

impl AnnexB {
    /// None when concatdec would not insert the filter (not H.264, no extradata, or
    /// extradata already in Annex B form).
    fn new(t: &Track) -> Option<AnnexB> {
        let e = &t.extradata;
        if t.codec != Codec::H264 || e.is_empty() || (e.len() >= 3 && e[..3] == [0, 0, 1]) || (e.len() >= 4 && e[..4] == [0, 0, 0, 1]) {
            return None;
        }
        if e.len() < 7 {
            return None;
        }
        // h264_extradata_to_annexb
        let length_size = (e[4] & 3) as usize + 1;
        let mut pos = 5;
        let mut sps = Vec::new();
        let mut pps = Vec::new();
        let n_sps = e[pos] & 0x1f;
        pos += 1;
        for _ in 0..n_sps {
            let len = u16::from_be_bytes([*e.get(pos)?, *e.get(pos + 1)?]) as usize;
            sps.push(e.get(pos + 2..pos + 2 + len)?.to_vec());
            pos += 2 + len;
        }
        let n_pps = *e.get(pos)?;
        pos += 1;
        for _ in 0..n_pps {
            let len = u16::from_be_bytes([*e.get(pos)?, *e.get(pos + 1)?]) as usize;
            pps.push(e.get(pos + 2..pos + 2 + len)?.to_vec());
            pos += 2 + len;
        }
        let avcc = write_avcc(&sps, &pps).unwrap_or_else(|| e.clone());
        Some(AnnexB { length_size, sps, pps, new_idr: true, idr_sps_seen: false, idr_pps_seen: false, avcc })
    }

    fn filter(&mut self, data: &[u8]) -> Result<Vec<u8>> {
        // h264_mp4toannexb_filter_ps: in-band parameter sets replace the stored ones
        let nals = self.split(data)?;
        let (mut sps_n, mut pps_n) = (0, 0);
        for n in &nals {
            match n[0] & 0x1f {
                7 => {
                    if sps_n == 0 {
                        self.sps.clear();
                    }
                    self.sps.push(n.to_vec());
                    sps_n += 1;
                }
                8 => {
                    if pps_n == 0 {
                        self.pps.clear();
                    }
                    self.pps.push(n.to_vec());
                    pps_n += 1;
                }
                _ => {}
            }
        }
        let (mut new_idr, mut sps_seen, mut pps_seen) = (self.new_idr, self.idr_sps_seen, self.idr_pps_seen);
        let mut out_nals: Vec<&[u8]> = Vec::new();
        let sps = self.sps.clone();
        let pps = self.pps.clone();
        for n in &nals {
            let ty = n[0] & 0x1f;
            if ty == 7 {
                sps_seen = true;
                new_idr = true;
            } else if ty == 8 {
                pps_seen = true;
                new_idr = true;
                if !sps_seen && !sps.is_empty() {
                    out_nals.extend(sps.iter().map(|v| v.as_slice()));
                    sps_seen = true;
                }
            }
            if !new_idr && ty == 5 && n.get(1).is_some_and(|b| b & 0x80 != 0) {
                new_idr = true;
            }
            if ty == 6 && n.get(1) == Some(&0) && !sps_seen && !pps_seen {
                if !sps.is_empty() {
                    out_nals.extend(sps.iter().map(|v| v.as_slice()));
                    sps_seen = true;
                }
                if !pps.is_empty() {
                    out_nals.extend(pps.iter().map(|v| v.as_slice()));
                    pps_seen = true;
                }
            }
            if new_idr && ty == 5 && !sps_seen && !pps_seen {
                out_nals.extend(sps.iter().map(|v| v.as_slice()));
                out_nals.extend(pps.iter().map(|v| v.as_slice()));
                new_idr = false;
            } else if new_idr && ty == 5 && sps_seen && !pps_seen {
                out_nals.extend(pps.iter().map(|v| v.as_slice()));
            }
            out_nals.push(n);
            if ty == 1 {
                new_idr = true;
                sps_seen = false;
                pps_seen = false;
            }
        }
        self.new_idr = new_idr;
        self.idr_sps_seen = sps_seen;
        self.idr_pps_seen = pps_seen;
        // Annex B, then ff_nal_parse_units: NAL units without their leading zero bytes, ending
        // where the next start code begins
        let mut annexb = Vec::with_capacity(data.len() + 64);
        let mut first = true;
        for n in &out_nals {
            annexb.extend_from_slice(if first { &[0, 0, 0, 1][..] } else { &[0, 0, 1][..] });
            annexb.extend_from_slice(n);
            first = false;
        }
        Ok(nal_parse_units(&annexb))
    }

    fn split<'a>(&self, data: &'a [u8]) -> Result<Vec<&'a [u8]>> {
        let mut out = Vec::new();
        let mut i = 0;
        while i < data.len() {
            ensure!(i + self.length_size <= data.len(), "Invalid data found when processing input (h264_mp4toannexb)");
            let mut n = 0usize;
            for b in &data[i..i + self.length_size] {
                n = (n << 8) | *b as usize;
            }
            i += self.length_size;
            ensure!(n <= data.len() - i, "Invalid data found when processing input (h264_mp4toannexb)");
            if n > 0 {
                out.push(&data[i..i + n]);
            }
            i += n;
        }
        Ok(out)
    }
}

/// `ff_nal_find_startcode`: the position of the next 00 00 01 (one byte earlier when a zero
/// precedes it), or the end.
fn find_startcode(d: &[u8], from: usize) -> usize {
    let mut i = from;
    while i + 3 <= d.len() {
        if d[i] == 0 && d[i + 1] == 0 && d[i + 2] == 1 {
            return if i > from && d[i - 1] == 0 { i - 1 } else { i };
        }
        i += 1;
    }
    d.len()
}

/// `ff_nal_parse_units`: Annex B to 4-byte length prefixes.
fn nal_parse_units(d: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(d.len() + 16);
    let mut start = find_startcode(d, 0);
    loop {
        while start < d.len() && d[start] == 0 {
            start += 1;
        }
        // skip the 01 of the start code
        if start >= d.len() {
            break;
        }
        start += 1;
        if start >= d.len() {
            break;
        }
        let end = find_startcode(d, start);
        out.extend_from_slice(&((end - start) as u32).to_be_bytes());
        out.extend_from_slice(&d[start..end]);
        start = end;
    }
    out
}

/// `ff_isom_write_avcc` for Annex B parameter sets.
fn write_avcc(sps: &[Vec<u8>], pps: &[Vec<u8>]) -> Option<Vec<u8>> {
    let first = sps.first()?;
    if first.len() + 2 < 6 || pps.is_empty() {
        return None;
    }
    let mut b = vec![1, first[1], first[2], first[3], 0xff, 0xe0 | sps.len() as u8];
    for s in sps {
        b.extend_from_slice(&(s.len() as u16).to_be_bytes());
        b.extend_from_slice(s);
    }
    b.push(pps.len() as u8);
    for p in pps {
        b.extend_from_slice(&(p.len() as u16).to_be_bytes());
        b.extend_from_slice(p);
    }
    if !matches!(first[1], 66 | 77 | 88) {
        let s = H264Sps::parse(first)?;
        b.push(0xfc | s.chroma_format_idc as u8);
        b.push(0xf8 | (s.bit_depth_luma - 8) as u8);
        b.push(0xf8 | (s.bit_depth_chroma - 8) as u8);
        b.push(0);
    }
    Some(b)
}

// ---------------------------------------------------------------------------------------
// The ffmpeg command line: input side, stream copy, muxing side
// ---------------------------------------------------------------------------------------

/// Per input stream (`DemuxStream`).
#[derive(Debug, Clone, Default)]
struct DemuxStream {
    saw_first_ts: bool,
    dts: i64,
    next_dts: Option<i64>,
    finished: bool,
}

/// Per output stream (`MuxStream` + `OutputStream`).
#[derive(Debug, Clone)]
pub(crate) struct CopyStream {
    pub(crate) started: bool,
    pub(crate) in_tb: Rational,
    pub(crate) out_tb: Rational,
    pub(crate) is_audio: bool,
    pub(crate) is_av: bool,
    pub(crate) sample_rate: i64,
    pub(crate) frame_size: i64,
    pub(crate) codec: Codec,
    pub(crate) channels: i64,
    pub(crate) last_mux_dts: Option<i64>,
    pub(crate) rescale_delta_last: Option<i64>,
}

/// A packet ready for the muxer, in the output stream's time base.
#[derive(Debug, Clone)]
pub(crate) struct OutPkt {
    pub(crate) stream: usize,
    pub(crate) pts: i64,
    pub(crate) dts: i64,
    pub(crate) duration: i64,
    pub(crate) key: bool,
    pub(crate) data: Vec<u8>,
    pub(crate) mp4x: PacketExtra,
    pub(crate) mkv_discard: i64,
}

/// The output file.
enum Output {
    Mp4(Box<Mp4Writer<File>>),
    Mkv { w: Box<MkvWriter<BufWriter<File>>>, il: Interleaver, neg: NegTs },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OutKind {
    Mp4(Mp4Flavor),
    Mkv,
    Webm,
}

pub(crate) fn out_kind(path: &Path) -> Result<OutKind> {
    let ext = path.extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
    Ok(match ext.as_str() {
        // .mov is written as MP4 (no QuickTime mode here, see the notes)
        "mp4" | "mov" => OutKind::Mp4(Mp4Flavor::Mp4),
        "m4a" | "m4v" | "m4b" => OutKind::Mp4(Mp4Flavor::Ipod),
        "3gp" => OutKind::Mp4(Mp4Flavor::ThreeGp),
        "mkv" | "mka" => OutKind::Mkv,
        "webm" => OutKind::Webm,
        _ => bail!("{}: no muxer for this file name (MP4, MOV, M4A, M4V, 3GP, MKV or WebM)", path.display()),
    })
}

/// How the run ends and what it shifts (the options of the two commands).
struct RunOptions {
    /// `-ss` as an input option (µs), None for join.
    seek_us: Option<i64>,
    /// `-to` as an input option (µs).
    stop_us: Option<i64>,
    make_zero: bool,
    faststart: bool,
    /// For progress: the time span expected (µs).
    span_us: Option<i64>,
}

fn join_with(parts: &[PathBuf], output: &Path, cancel: &AtomicBool, progress: &dyn Fn(f32), o: &CopyOptions) -> Result<()> {
    if parts.iter().any(|p| same_file(p, output)) {
        bail!("{}: the output must not be one of the parts", output.display());
    }
    let kind = out_kind(output)?;
    let mut src = Concat::open(parts)?;
    let mkv_opts = src.input.mkv_opts.clone();
    let mp4_mux = src.input.mp4_mux.clone();
    let faststart = output.extension().is_some_and(|e| e == "mp4");
    let span = src.total_us;
    let run = RunOptions { seek_us: None, stop_us: None, make_zero: false, faststart, span_us: span };
    // concat has no global metadata: no creation time, no tags
    let mkv_opts = mkv_opts.map(|(mut m, w)| {
        m.metadata.clear();
        m.title = None;
        (m, w)
    });
    run_copy(&mut src, output, kind, &run, &mp4_mux, mkv_opts, None, o, cancel, progress)
}

fn trim_with(input: &Path, output: &Path, start: f64, end: f64, cancel: &AtomicBool, progress: &dyn Fn(f32), o: &CopyOptions) -> Result<()> {
    ensure!(start.is_finite() && end.is_finite(), "bad trim range");
    if same_file(input, output) {
        bail!("{}: the output must not be the input", output.display());
    }
    let kind = out_kind(output)?;
    // Captare printed both with {:.3}; ffmpeg parses them to microseconds (av_parse_time)
    let ss = parse_time_us(&format!("{start:.3}"))?;
    let to = parse_time_us(&format!("{end:.3}"))?;
    // ffmpeg_demux.c ifile_open: -to before or at -ss is an error
    if to <= ss {
        bail!("-to value smaller than -ss; aborting.");
    }
    let mut src = Input::open(input)?;
    let run = RunOptions { seek_us: Some(ss), stop_us: Some(to), make_zero: true, faststart: false, span_us: Some(to - ss) };
    let mp4_mux = src.mp4_mux.clone();
    let mkv_opts = src.mkv_opts.clone();
    let ct = src.creation_time;
    // input seeking (-ss before -i)
    let mut ts = ss + src.start_us.unwrap_or(0);
    if !src.seeks_to_pts() && src.streams.iter().any(|s| s.track.is_video() && s.video_delay > 0) {
        ts -= 3 * AV_TIME_BASE / 23;
    }
    if let Err(e) = src.seek(ts) {
        log::warn!("could not seek to position {:.3}: {e:#}", (ss + src.start_us.unwrap_or(0)) as f64 / AV_TIME_BASE as f64);
    }
    run_copy(&mut src, output, kind, &run, &mp4_mux, mkv_opts, ct, o, cancel, progress)
}

#[allow(clippy::too_many_arguments)]
fn run_copy(
    src: &mut dyn Source,
    output: &Path,
    kind: OutKind,
    run: &RunOptions,
    mp4_mux: &[Mp4TrackOptions],
    mkv_opts: Option<(MkvOptions, bool)>,
    creation_time: Option<u64>,
    o: &CopyOptions,
    cancel: &AtomicBool,
    progress: &dyn Fn(f32),
) -> Result<()> {
    let streams: Vec<StreamInfo> = src.streams().to_vec();
    // -map 0: every stream; the ones no muxer here takes are left out (see the notes)
    let mapped: Vec<usize> = (0..streams.len()).filter(|&i| !matches!(streams[i].track.kind, TrackKind::Other)).collect();
    ensure!(!mapped.is_empty(), "Output file does not contain any stream");
    let mut out_index = vec![None; streams.len()];
    for (k, &i) in mapped.iter().enumerate() {
        out_index[i] = Some(k);
    }
    // output streams and their time bases (streamcopy_init + the muxer's init)
    let mut copies = Vec::new();
    let mut out_tracks = Vec::new();
    for &i in &mapped {
        let s = &streams[i];
        let in_tb = reduce(s.tb());
        let out_tb = match kind {
            OutKind::Mp4(_) => match s.track.kind {
                TrackKind::Audio { sample_rate, .. } => Rational::new(1, sample_rate as i64),
                _ => {
                    let mut ts = in_tb.den;
                    while ts < 10000 {
                        ts *= 2;
                    }
                    Rational::new(1, ts)
                }
            },
            OutKind::Mkv | OutKind::Webm => MS,
        };
        let channels = match s.track.kind {
            TrackKind::Audio { channels, .. } => channels as i64,
            _ => 0,
        };
        copies.push(CopyStream {
            started: false,
            in_tb: s.tb(),
            out_tb,
            is_audio: s.track.is_audio(),
            is_av: s.track.is_audio() || s.track.is_video(),
            sample_rate: s.sample_rate(),
            frame_size: s.frame_size,
            codec: s.track.codec,
            channels,
            last_mux_dts: None,
            rescale_delta_last: None,
        });
        let mut t = s.track.clone();
        t.time_base = out_tb;
        if let TrackKind::Video { frame_rate, .. } = &mut t.kind {
            *frame_rate = s.avg_frame_rate;
        }
        out_tracks.push(t);
    }

    let mut out = match kind {
        OutKind::Mp4(flavor) => {
            let mut opts = Mp4Options {
                faststart: run.faststart,
                encoding_tool: if o.bitexact { None } else { Mp4Options::default().encoding_tool },
                creation_time,
                tracks: mapped.iter().map(|&i| mp4_mux.get(i).cloned().unwrap_or_default()).collect(),
                ..Mp4Options::default()
            };
            // -c copy keeps the input's HEVC tag when the mp4 muxer knows it, else hev1
            if let Some(h) = mapped.iter().map(|&i| &streams[i].track).find(|t| t.codec == Codec::Hevc) {
                opts.hevc_tag = if h.codec_tag == "hvc1" { *b"hvc1" } else { *b"hev1" };
            }
            let mut w = Mp4Writer::create_flavored(output, &out_tracks, opts, flavor)?;
            for (k, &i) in mapped.iter().enumerate() {
                if let Some(m) = streams[i].matrix {
                    w.set_display_matrix(k, m);
                }
            }
            if run.make_zero {
                w.set_avoid_negative_ts_make_zero();
            }
            Output::Mp4(Box::new(w))
        }
        OutKind::Mkv | OutKind::Webm => {
            let webm = kind == OutKind::Webm;
            let mut opts = match mkv_opts {
                Some((mut m, _)) => {
                    m.webm = webm;
                    m.tracks = mapped.iter().map(|&i| m.tracks.get(i).cloned().unwrap_or_default()).collect();
                    m
                }
                None => MkvOptions { webm, tracks: vec![MkvTrackOptions::default(); mapped.len()], ..MkvOptions::default() },
            };
            if webm {
                opts.write_crc = false;
            }
            if o.bitexact {
                opts.bitexact = true;
                opts.app = "Lavf".into();
                set_encoder(&mut opts.metadata, None);
            } else {
                let app = MkvOptions::default().app;
                set_encoder(&mut opts.metadata, Some(&app));
                opts.app = app;
            }
            // matroskaenc: ts_offset / lowest_ts_allowed from the initial padding
            let lowest: Vec<i64> = mapped
                .iter()
                .enumerate()
                .map(|(k, &i)| {
                    let pad = opts.tracks.get(k).and_then(|t| t.initial_padding).unwrap_or(0);
                    let sr = streams[i].sample_rate();
                    if streams[i].track.is_audio() && pad != 0 && sr > 0 { -rescale_q(pad, Rational::new(1, sr), MS) } else { 0 }
                })
                .collect();
            let w = MkvWriter::with_options(BufWriter::new(File::create(output).with_context(|| format!("creating {}", output.display()))?), &out_tracks, opts)?;
            let codecs: Vec<Codec> = out_tracks.iter().map(|t| t.codec).collect();
            // -avoid_negative_ts make_zero (dts based once set explicitly); else matroskaenc's
            // default make_non_negative on pts
            let neg = NegTs { make_zero: run.make_zero, use_pts: !run.make_zero, lowest, offsets: None };
            Output::Mkv { w: Box::new(w), il: Interleaver::new(codecs), neg }
        }
    };

    let result = copy_packets(src, &streams, &out_index, &mut copies, &mut out, run, cancel, progress);
    match result {
        Ok(()) => {
            match out {
                Output::Mp4(w) => {
                    w.finish()?;
                }
                Output::Mkv { mut w, mut il, mut neg } => {
                    while let Some(p) = il.pop(true) {
                        write_mkv(&mut w, &mut neg, &il, p)?;
                    }
                    w.finish()?;
                }
            }
            progress(1.0);
            Ok(())
        }
        Err(e) => {
            drop(out);
            let _ = std::fs::remove_file(output);
            Err(e)
        }
    }
}

/// mux.c: the muxer identification string (`av_dict_set`: an existing entry is replaced by
/// the last one and the new value goes to the end; with bitexact the entry is removed).
pub(crate) fn set_encoder(meta: &mut Vec<(String, String)>, v: Option<&str>) {
    if let Some(i) = meta.iter().position(|(k, _)| k.eq_ignore_ascii_case("encoder")) {
        meta.swap_remove(i);
    }
    if let Some(v) = v {
        meta.push(("encoder".into(), v.into()));
    }
}

#[allow(clippy::too_many_arguments)]
fn copy_packets(
    src: &mut dyn Source,
    streams: &[StreamInfo],
    out_index: &[Option<usize>],
    copies: &mut [CopyStream],
    out: &mut Output,
    run: &RunOptions,
    cancel: &AtomicBool,
    progress: &dyn Fn(f32),
) -> Result<()> {
    // f->ts_offset = -(ss + ic->start_time) (no -copyts)
    let ts_offset = -(run.seek_us.unwrap_or(0) + src.start_us().unwrap_or(0));
    let recording_time = run.stop_us.map(|to| to - run.seek_us.unwrap_or(0));
    let mut ds: Vec<DemuxStream> = vec![DemuxStream::default(); streams.len()];
    let used = out_index.iter().filter(|x| x.is_some()).count();
    let mut finished = 0usize;
    let mut last_report = std::time::Instant::now();
    loop {
        if cancel.load(Ordering::Relaxed) {
            bail!("cancelled");
        }
        let p = match src.next() {
            Ok(Some(p)) => p,
            Ok(None) => break,
            Err(e) => {
                // ffmpeg: "Error during demuxing", the input ends here
                log::warn!("Error during demuxing: {e:#}");
                break;
            }
        };
        let Some(&Some(k)) = out_index.get(p.stream) else { continue };
        let s = &streams[p.stream];
        let d = &mut ds[p.stream];
        if d.finished {
            continue;
        }
        let mut p = p;
        // ts_fixup
        let off = rescale_q(ts_offset, US, s.tb());
        p.dts = p.dts.map(|t| t + off);
        p.pts = p.pts.map(|t| t + off);
        // ts_discontinuity_detect (formats without AVFMT_TS_DISCONT)
        if let (Some(next), Some(dts)) = (d.next_dts, p.dts) {
            let pkt_dts = rescale_q(dts, s.tb(), US);
            if pkt_dts.abs_diff(next) > (DTS_ERROR_THRESHOLD * AV_TIME_BASE) as u64 {
                log::warn!("DTS {dts}, next:{next} st:{} invalid dropping", p.stream);
                p.dts = None;
            }
            if let Some(pts) = p.pts
                && rescale_q(pts, s.tb(), US).abs_diff(next) > (DTS_ERROR_THRESHOLD * AV_TIME_BASE) as u64
            {
                log::warn!("PTS {pts}, next:{next} invalid dropping st:{}", p.stream);
                p.pts = None;
            }
        }
        // ist_dts_update
        if !d.saw_first_ts {
            d.dts = match s.avg_frame_rate.filter(|r| r.num != 0 && r.den != 0) {
                Some(r) if s.track.is_video() => (-((s.video_delay as i64) * AV_TIME_BASE) as f64 / r.as_f64()) as i64,
                _ => 0,
            };
            if let Some(pts) = p.pts {
                d.dts = d.dts.saturating_add(rescale_q(pts, s.tb(), US));
            }
            d.saw_first_ts = true;
        }
        if d.next_dts.is_none() {
            d.next_dts = Some(d.dts);
        }
        if let Some(dts) = p.dts {
            d.dts = rescale_q(dts, s.tb(), US);
            d.next_dts = Some(d.dts);
        }
        d.dts = d.next_dts.unwrap_or(d.dts);
        let dts_est = d.dts;
        let mut next = d.dts;
        if s.track.is_audio() {
            let sr = s.sample_rate();
            if sr > 0 {
                next = next.saturating_add(AV_TIME_BASE * s.frame_size / sr);
            } else {
                next = next.saturating_add(rescale_q(p.duration, s.tb(), US));
            }
        } else if s.track.is_video() && p.duration != 0 {
            next = next.saturating_add(rescale_q(p.duration, s.tb(), US));
        }
        d.next_dts = Some(next);
        // -to: this stream's copy ends at the first packet at or past the end
        if let Some(rt) = recording_time
            && d.dts >= rt
        {
            d.finished = true;
            finished += 1;
            if finished == used {
                break;
            }
            continue;
        }
        // of_streamcopy
        let c = &mut copies[k];
        if !c.started && !p.key {
            continue;
        }
        if p.dts.is_none() {
            p.dts = Some(rescale_q(dts_est, US, c.in_tb));
        } else if c.is_audio {
            p.pts = p.dts;
        }
        c.started = true;
        let op = mux_fixup(c, k, p)?;
        if last_report.elapsed().as_millis() >= 500 {
            last_report = std::time::Instant::now();
            if let Some(span) = run.span_us.filter(|&s| s > 0) {
                let t = rescale_q(op.dts, c.out_tb, US);
                progress((t as f64 / span as f64).clamp(0.0, 1.0) as f32);
            }
        }
        match out {
            Output::Mp4(w) => w.write_packet_ext(
                crate::types::Packet { track: op.stream, pts: op.pts, dts: op.dts, duration: op.duration, keyframe: op.key, data: op.data },
                op.mp4x,
            )?,
            Output::Mkv { w, il, neg } => {
                il.push(op);
                while let Some(p) = il.pop(false) {
                    write_mkv(w, neg, il, p)?;
                }
            }
        }
    }
    Ok(())
}

/// `mux_fixup_ts` (ffmpeg_mux.c): to the output time base, then the dts sanity fixes.
pub(crate) fn mux_fixup(c: &mut CopyStream, k: usize, p: Pkt) -> Result<OutPkt> {
    let in_dts = p.dts.context("packet without dts")?;
    let (mut pts, mut dts, duration);
    if c.is_audio {
        let mut fd = audio_frame_duration(c.codec, c.sample_rate, c.channels, p.data.len());
        if fd == 0 {
            fd = c.frame_size;
        }
        dts = rescale_delta(c.in_tb, in_dts, Rational::new(1, c.sample_rate.max(1)), fd, &mut c.rescale_delta_last, c.out_tb);
        pts = dts;
        duration = rescale_q(p.duration, c.in_tb, c.out_tb);
    } else {
        dts = rescale_q(in_dts, c.in_tb, c.out_tb);
        pts = p.pts.map(|t| rescale_q(t, c.in_tb, c.out_tb)).unwrap_or(dts);
        duration = rescale_q(p.duration, c.in_tb, c.out_tb);
    }
    if dts > pts {
        log::warn!("Invalid DTS: {dts} PTS: {pts}, replacing by guess");
        let v = match c.last_mux_dts {
            Some(l) => l.clamp(pts.saturating_sub(1), dts.saturating_sub(1)),
            None => pts.saturating_sub(1),
        }
        .saturating_add(1);
        pts = v;
        dts = v;
    }
    if c.is_av
        && let Some(last) = c.last_mux_dts
    {
        let max = last.saturating_add(c.strict_step());
        if dts < max {
            log::debug!("Non-monotonic DTS; previous: {last}, current: {dts}; changing to {max}");
            if pts >= dts {
                pts = pts.max(max);
            }
            dts = max;
        }
    }
    c.last_mux_dts = Some(dts);
    Ok(OutPkt { stream: k, pts, dts, duration, key: p.key, data: p.data, mp4x: p.mp4x, mkv_discard: p.mkv_discard })
}

impl CopyStream {
    /// `!(oformat->flags & AVFMT_TS_NONSTRICT)`: 1 for mov, 0 for Matroska (whose streams
    /// all have the 1/1000 time base here).
    fn strict_step(&self) -> i64 {
        if self.out_tb == MS { 0 } else { 1 }
    }
}

pub(crate) fn write_mkv(w: &mut MkvWriter<BufWriter<File>>, neg: &mut NegTs, il: &Interleaver, mut p: OutPkt) -> Result<()> {
    neg.apply(&mut p, il);
    let pkt = crate::types::Packet { track: p.stream, pts: p.pts, dts: p.dts, duration: p.duration, keyframe: p.key, data: p.data };
    w.write_packet_with(&pkt, BlockExtra { discard_padding: p.mkv_discard })
}

/// mux.c `handle_avoid_negative_ts` for the Matroska output (all streams in 1/1000).
pub(crate) struct NegTs {
    pub(crate) make_zero: bool,
    pub(crate) use_pts: bool,
    /// `lowest_ts_allowed` per stream.
    pub(crate) lowest: Vec<i64>,
    pub(crate) offsets: Option<Vec<i64>>,
}

impl NegTs {
    fn apply(&mut self, p: &mut OutPkt, il: &Interleaver) {
        if self.offsets.is_none() {
            let mut ts = if self.use_pts { p.pts } else { p.dts } - self.lowest[p.stream];
            for q in &il.queue {
                let c = if self.use_pts { q.pts } else { q.dts } - self.lowest[q.stream];
                ts = ts.min(c);
            }
            let off = if ts < 0 || (ts > 0 && self.make_zero) { -ts } else { 0 };
            self.offsets = Some(vec![off; self.lowest.len()]);
        }
        let off = self.offsets.as_ref().map_or(0, |o| o[p.stream]);
        p.dts = p.dts.saturating_add(off);
        p.pts = p.pts.saturating_add(off);
    }
}

/// `ff_interleave_packet_per_dts` (mux.c) for streams that all use the 1/1000 time base;
/// with one stream, `ff_interleave_packet_passthrough`.
pub(crate) struct Interleaver {
    pub(crate) queue: VecDeque<OutPkt>,
    count: Vec<usize>,
    codecs: Vec<Codec>,
}

impl Interleaver {
    pub(crate) fn new(codecs: Vec<Codec>) -> Interleaver {
        Interleaver { queue: VecDeque::new(), count: vec![0; codecs.len()], codecs }
    }

    pub(crate) fn push(&mut self, p: OutPkt) {
        let s = p.stream;
        let before = |pkt: &OutPkt, next: &OutPkt| next.dts > pkt.dts || (next.dts == pkt.dts && pkt.stream < next.stream);
        let start = self.queue.iter().rposition(|q| q.stream == s).map(|i| i + 1).unwrap_or(0);
        let mut at = self.queue.len();
        if start < self.queue.len()
            && self.queue.back().is_some_and(|t| before(&p, t))
            && let Some(i) = self.queue.iter().skip(start).position(|q| before(&p, q))
        {
            at = start + i;
        }
        self.queue.insert(at, p);
        self.count[s] += 1;
    }

    pub(crate) fn pop(&mut self, mut flush: bool) -> Option<OutPkt> {
        if self.codecs.len() <= 1 {
            let p = self.queue.pop_front()?;
            self.count[p.stream] -= 1;
            return Some(p);
        }
        let mut stream_count = 0;
        let mut noninterleaved = 0;
        for (i, &n) in self.count.iter().enumerate() {
            if n > 0 {
                stream_count += 1;
            } else if !matches!(self.codecs[i], Codec::Vp8 | Codec::Vp9) {
                noninterleaved += 1;
            }
        }
        if stream_count == self.codecs.len() {
            flush = true;
        }
        if !flush
            && self.codecs.len() == stream_count + noninterleaved
            && let Some(top) = self.queue.front()
        {
            let top_dts = rescale_q(top.dts, MS, US);
            let mut delta = i64::MIN;
            for i in 0..self.codecs.len() {
                if self.count[i] == 0 {
                    continue;
                }
                if let Some(last) = self.queue.iter().rev().find(|q| q.stream == i) {
                    delta = delta.max(rescale_q(last.dts, MS, US) - top_dts);
                }
            }
            if delta > MAX_INTERLEAVE_DELTA {
                flush = true;
            }
        }
        if stream_count > 0 && flush {
            let p = self.queue.pop_front()?;
            self.count[p.stream] -= 1;
            Some(p)
        } else {
            None
        }
    }
}

/// The probe's fallback (Captare's `measure_duration`): `-map 0:v? -map 0:a? -c copy
/// -progress pipe:1 -f null -` and its last `out_time_us`, which is the largest
/// `dts + duration` the muxer was sent (fftools `progressing_dts`), after the input's ts
/// offset. None when that is not positive.
fn measure_duration(mut input: Input) -> Result<Option<f64>> {
    let ts_offset = -input.start_us.unwrap_or(0);
    let mut last: Vec<Option<i64>> = vec![None; input.streams.len()];
    loop {
        let p = match input.read() {
            Ok(Some(p)) => p,
            Ok(None) | Err(_) => break,
        };
        let s = &input.streams[p.stream];
        if matches!(s.track.kind, TrackKind::Other) {
            continue;
        }
        if let Some(dts) = p.dts {
            let dts = dts.saturating_add(rescale_q(ts_offset, US, s.tb()));
            last[p.stream] = Some(rescale_q(dts.saturating_add(p.duration), s.tb(), US));
        }
    }
    let us = last.iter().flatten().copied().max();
    Ok(us.filter(|&u| u > 0).map(|u| u as f64 / 1e6))
}

// ---------------------------------------------------------------------------------------
// Small helpers ported from libavutil / libavformat / libavcodec
// ---------------------------------------------------------------------------------------

/// `av_rescale_delta` (mathematics.c).
fn rescale_delta(in_tb: Rational, in_ts: i64, fs_tb: Rational, duration: i64, last: &mut Option<i64>, out_tb: Rational) -> i64 {
    let rq = |a: i64, b: Rational, c: Rational, r: Round| rescale_rnd(a, b.num * c.den, c.num * b.den, r);
    let simple = |last: &mut Option<i64>| {
        *last = Some(rescale_q(in_ts, in_tb, fs_tb) + duration);
        rescale_q(in_ts, in_tb, out_tb)
    };
    let Some(l) = *last else { return simple(last) };
    if duration == 0 || in_tb.num * out_tb.den <= out_tb.num * in_tb.den {
        return simple(last);
    }
    let a = rq(2 * in_ts - 1, in_tb, fs_tb, Round::Down) >> 1;
    let b = (rq(2 * in_ts + 1, in_tb, fs_tb, Round::Up) + 1) >> 1;
    if l < 2 * a - b || l > 2 * b - a {
        return simple(last);
    }
    let this = l.clamp(a, b);
    *last = Some(this + duration);
    rescale_q(this, fs_tb, out_tb)
}

/// `av_get_audio_frame_duration2` for the codecs Captare copies.
fn audio_frame_duration(codec: Codec, sample_rate: i64, channels: i64, size: usize) -> i64 {
    match codec {
        Codec::PcmS16le if channels > 0 => size as i64 / (2 * channels),
        Codec::PcmF32le if channels > 0 => size as i64 / (4 * channels),
        Codec::Mp3 => {
            if sample_rate > 0 && sample_rate <= 24000 {
                576
            } else {
                1152
            }
        }
        _ => 0,
    }
}

/// `codecpar->frame_size` after `avformat_find_stream_info` (the decoders set it).
fn audio_frame_size(t: &Track) -> i64 {
    match t.codec {
        Codec::Aac => {
            // frameLengthFlag: 960-sample frames
            if t.extradata.len() >= 2 && (t.extradata[1] >> 2) & 1 == 1 && (t.extradata[0] >> 3) == 2 { 960 } else { 1024 }
        }
        Codec::Mp3 => 1152,
        Codec::Opus => 960,
        _ => 0,
    }
}

fn frame_rate(t: &Track) -> Option<Rational> {
    match t.kind {
        TrackKind::Video { frame_rate, .. } => frame_rate.filter(|r| r.num > 0 && r.den > 0),
        _ => None,
    }
}

pub(crate) fn reduce(r: Rational) -> Rational {
    let (mut a, mut b) = (r.num.abs(), r.den.abs());
    while b != 0 {
        (a, b) = (b, a % b);
    }
    let g = a.max(1);
    Rational::new(r.num / g, r.den / g)
}

/// `av_parse_time` for the "S.mmm" strings Captare passed.
fn parse_time_us(s: &str) -> Result<i64> {
    let neg = s.starts_with('-');
    let s = s.trim_start_matches('-');
    let (int, frac) = s.split_once('.').unwrap_or((s, ""));
    let secs: i64 = int.parse().map_err(|_| anyhow!("Invalid duration specification: {s}"))?;
    let mut us = 0i64;
    let mut mul = 100_000;
    for c in frac.chars().take(6) {
        let d = c.to_digit(10).ok_or_else(|| anyhow!("Invalid duration specification: {s}"))? as i64;
        us += d * mul;
        mul /= 10;
    }
    let v = secs.checked_mul(AV_TIME_BASE).and_then(|x| x.checked_add(us)).ok_or_else(|| anyhow!("time out of range"))?;
    Ok(if neg { -v } else { v })
}

fn same_file(a: &Path, b: &Path) -> bool {
    match (a.canonicalize(), b.canonicalize()) {
        (Ok(x), Ok(y)) => x == y,
        _ => a == b,
    }
}

/// dump.c `print_fps`, without the unit.
fn print_fps(d: f64) -> String {
    let v = (d as f32 * 100.0).round_ties_even() as i64 as u64;
    if v == 0 {
        format!("{d:1.4}")
    } else if !v.is_multiple_of(100) {
        format!("{d:3.2}")
    } else if !v.is_multiple_of(100 * 1000) {
        format!("{d:1.0}")
    } else {
        format!("{:1.0}k", d / 1000.0)
    }
}

/// Captare's parse of a printed rate (`"29.97".parse()`, 0 for "1k").
fn parse_printed(s: &str) -> f64 {
    s.trim().parse().unwrap_or(0.0)
}

/// `av_display_rotation_get` (display.c): counter-clockwise degrees.
pub(crate) fn display_rotation_get(m: &[i32; 9]) -> f64 {
    let conv = |x: i32| x as f64 / (1 << 16) as f64;
    let s0 = conv(m[0]).hypot(conv(m[3]));
    let s1 = conv(m[1]).hypot(conv(m[4]));
    if s0 == 0.0 || s1 == 0.0 {
        return f64::NAN;
    }
    let r = (conv(m[1]) / s1).atan2(conv(m[0]) / s0) * 180.0 / std::f64::consts::PI;
    -r
}

/// cmdutils.c `get_rotation` from the printed rotation: clockwise, in 0..360, then the
/// filter ffmpeg picks (multiples of 90).
pub(crate) fn autorotate_from(rotation: f64) -> u32 {
    if rotation == 0.0 || !rotation.is_finite() {
        return 0;
    }
    let mut theta = -rotation.round();
    theta -= 360.0 * (theta / 360.0 + 0.9 / 360.0).floor();
    if (theta - 90.0).abs() < 1.0 {
        90
    } else if (theta - 180.0).abs() < 1.0 {
        180
    } else if (theta - 270.0).abs() < 1.0 {
        270
    } else {
        0
    }
}

/// FFmpeg's codec name (`avcodec_get_name`) for a track, also for codecs captare-media does
/// not know by their container id (matroska.c `ff_mkv_codec_tags`, isom.c tables).
pub(crate) fn codec_name(t: &Track) -> &'static str {
    if t.codec != Codec::Other {
        return t.codec.name();
    }
    let tag = t.codec_tag.as_str();
    let mkv: &[(&str, &str)] = &[
        ("V_MPEG4/ISO/AVC", "h264"),
        ("V_MPEG4/ISO/ASP", "mpeg4"),
        ("V_MPEG4/ISO/SP", "mpeg4"),
        ("V_MPEG4/ISO/AP", "mpeg4"),
        ("V_MPEG4/MS/V3", "msmpeg4v3"),
        ("V_MPEG1", "mpeg1video"),
        ("V_MPEG2", "mpeg2video"),
        ("V_MJPEG", "mjpeg"),
        ("V_THEORA", "theora"),
        ("V_PRORES", "prores"),
        ("V_FFV1", "ffv1"),
        ("V_SNOW", "snow"),
        ("V_DIRAC", "dirac"),
        ("V_UNCOMPRESSED", "rawvideo"),
        ("A_MPEG/L3", "mp3"),
        ("A_MPEG/L2", "mp2"),
        ("A_MPEG/L1", "mp1"),
        ("A_AC3", "ac3"),
        ("A_EAC3", "eac3"),
        ("A_DTS", "dts"),
        ("A_TRUEHD", "truehd"),
        ("A_ALAC", "alac"),
        ("A_WAVPACK4", "wavpack"),
        ("A_TTA1", "tta"),
        ("A_PCM/INT/BIG", "pcm_s16be"),
        ("A_MS/ACM", "unknown"),
        ("S_TEXT/UTF8", "subrip"),
        ("S_TEXT/ASS", "ass"),
        ("S_TEXT/WEBVTT", "webvtt"),
    ];
    for (id, name) in mkv {
        if tag.starts_with(id) {
            return name;
        }
    }
    if let Some(name) = crate::audio::pcm::name(tag) {
        return name;
    }
    match tag {
        "mp4v" | "DIVX" | "XVID" | "FMP4" => "mpeg4",
        "mp4v.6A" | "m1v " | "m1v1" | "mpeg" | "mp1v" => "mpeg1video",
        "mp4v.60" | "mp4v.61" | "mp4v.62" | "mp4v.63" | "mp4v.64" | "mp4v.65" | "m2v1" | "mp2v" | "AVmp" | "xdhd" | "xdh2" => "mpeg2video",
        // Camcorders' kinds of MPEG-2: HDV, IMX, XDCAM HD422 and EX.
        t if t.len() == 4 && ["hdv", "mx3", "mx4", "mx5", "xd5", "xdv"].contains(&t.get(..3).unwrap_or_default()) => "mpeg2video",
        "jpeg" | "mjpa" | "AVDJ" | "dmb1" => "mjpeg",
        "s263" | "h263" | "H263" => "h263",
        "apch" | "apcn" | "apcs" | "apco" | "ap4h" | "ap4x" => "prores",
        "ac-3" | "mp4a.A5" => "ac3",
        "ec-3" | "mp4a.A6" => "eac3",
        "mp4a.A9" | "mp4a.AC" | "dtsc" | "dtsh" | "dtsl" | "dtse" | "dtsx" => "dts",
        "mlpa" => "truehd",
        "alac" => "alac",
        "samr" => "amr_nb",
        "sawb" => "amr_wb",
        "twos" => "pcm_s16be",
        "sowt" => "pcm_s16le",
        "ulaw" => "pcm_mulaw",
        "alaw" => "pcm_alaw",
        "ima4" => "adpcm_ima_qt",
        "mp4s" => "mov_text",
        "tx3g" | "text" => "mov_text",
        "vp08" => "vp8",
        _ => "unknown",
    }
}

// ---------------------------------------------------------------------------------------
// Reorder depth (FFmpeg's has_b_frames) from the parameter sets
// ---------------------------------------------------------------------------------------

/// `codecpar->video_delay` after `avformat_find_stream_info`: the decoder's `has_b_frames`.
/// H.264: the SPS's max_num_reorder_frames when its VUI has bitstream restrictions (else
/// 0: the decoder would find the depth while decoding; not reproduced, see the notes).
/// HEVC: sps_max_num_reorder_pics of the highest sub-layer.
pub(crate) fn video_delay(t: &Track) -> usize {
    if !t.is_video() {
        return 0;
    }
    match t.codec {
        Codec::H264 => avcc_first_sps(&t.extradata).and_then(|s| H264Sps::parse(&s)).map_or(0, |s| s.reorder()),
        Codec::Hevc => hevc_reorder(&t.extradata).unwrap_or(0),
        _ => 0,
    }
}

fn avcc_first_sps(e: &[u8]) -> Option<Vec<u8>> {
    if e.len() < 8 || e[0] != 1 || e[5] & 0x1f == 0 {
        return None;
    }
    let len = u16::from_be_bytes([e[6], e[7]]) as usize;
    Some(e.get(8..8 + len)?.to_vec())
}

/// RBSP of a NAL unit (emulation prevention removed), after `header` bytes.
fn rbsp(nal: &[u8], header: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(nal.len());
    let mut zeros = 0;
    for &b in nal.iter().skip(header) {
        if zeros >= 2 && b == 3 {
            zeros = 0;
            continue;
        }
        zeros = if b == 0 { zeros + 1 } else { 0 };
        out.push(b);
    }
    out
}

struct Bits<'a> {
    d: &'a [u8],
    pos: usize,
}

impl Bits<'_> {
    fn bit(&mut self) -> Option<u32> {
        let byte = *self.d.get(self.pos / 8)?;
        let b = (byte >> (7 - self.pos % 8)) & 1;
        self.pos += 1;
        Some(b as u32)
    }

    fn bits(&mut self, n: u32) -> Option<u32> {
        let mut v = 0u32;
        for _ in 0..n {
            v = (v << 1) | self.bit()?;
        }
        Some(v)
    }

    fn skip(&mut self, n: usize) -> Option<()> {
        self.pos += n;
        (self.pos <= self.d.len() * 8).then_some(())
    }

    fn ue(&mut self) -> Option<u32> {
        let mut lz = 0;
        while self.bit()? == 0 {
            lz += 1;
            if lz > 31 {
                return None;
            }
        }
        Some(((1u64 << lz) - 1 + self.bits(lz)? as u64).min(u32::MAX as u64) as u32)
    }

    fn se(&mut self) -> Option<i64> {
        let v = self.ue()? as i64;
        Some(if v & 1 != 0 { (v + 1) / 2 } else { -(v / 2) })
    }
}

/// What the H.264 SPS says about reordering and its format (h264_ps.c).
struct H264Sps {
    chroma_format_idc: u32,
    bit_depth_luma: u32,
    bit_depth_chroma: u32,
    bitstream_restriction: bool,
    num_reorder_frames: u32,
}

impl H264Sps {
    /// `nal` includes its one-byte header.
    fn parse(nal: &[u8]) -> Option<H264Sps> {
        let d = rbsp(nal, 1);
        let g = &mut Bits { d: &d, pos: 0 };
        let profile = g.bits(8)?;
        g.skip(16)?;
        g.ue()?;
        let mut s = H264Sps { chroma_format_idc: 1, bit_depth_luma: 8, bit_depth_chroma: 8, bitstream_restriction: false, num_reorder_frames: 0 };
        if matches!(profile, 100 | 110 | 122 | 244 | 44 | 83 | 86 | 118 | 128 | 138 | 139 | 134 | 135) {
            s.chroma_format_idc = g.ue()?;
            if s.chroma_format_idc == 3 {
                g.skip(1)?;
            }
            s.bit_depth_luma = g.ue()? + 8;
            s.bit_depth_chroma = g.ue()? + 8;
            g.skip(1)?;
            if g.bit()? != 0 {
                for i in 0..if s.chroma_format_idc != 3 { 8 } else { 12 } {
                    if g.bit()? != 0 {
                        let size = if i < 6 { 16 } else { 64 };
                        let (mut last, mut next) = (8i64, 8i64);
                        for _ in 0..size {
                            if next != 0 {
                                next = (last + g.se()? + 256).rem_euclid(256);
                            }
                            if next != 0 {
                                last = next;
                            }
                        }
                    }
                }
            }
        }
        g.ue()?;
        match g.ue()? {
            0 => {
                g.ue()?;
            }
            1 => {
                g.skip(1)?;
                g.se()?;
                g.se()?;
                for _ in 0..g.ue()?.min(256) {
                    g.se()?;
                }
            }
            _ => {}
        }
        g.ue()?; // max_num_ref_frames
        g.skip(1)?;
        g.ue()?;
        g.ue()?;
        if g.bit()? == 0 {
            g.skip(1)?;
        }
        g.skip(1)?;
        if g.bit()? != 0 {
            for _ in 0..4 {
                g.ue()?;
            }
        }
        if g.bit()? == 0 {
            return Some(s);
        }
        // VUI (h2645_vui.c + h264_ps.c decode_vui_parameters)
        if g.bit()? != 0 && g.bits(8)? == 255 {
            g.skip(32)?;
        }
        if g.bit()? != 0 {
            g.skip(1)?;
        }
        if g.bit()? != 0 {
            g.skip(4)?;
            if g.bit()? != 0 {
                g.skip(24)?;
            }
        }
        if g.bit()? != 0 {
            g.ue()?;
            g.ue()?;
        }
        if g.bit()? != 0 {
            g.skip(65)?;
        }
        let nal_hrd = g.bit()? != 0;
        if nal_hrd {
            hrd(g)?;
        }
        let vcl_hrd = g.bit()? != 0;
        if vcl_hrd {
            hrd(g)?;
        }
        if nal_hrd || vcl_hrd {
            g.skip(1)?;
        }
        g.skip(1)?;
        if g.bit()? != 0 {
            g.skip(1)?;
            for _ in 0..4 {
                g.ue()?;
            }
            let reorder = g.ue()?;
            g.ue()?;
            s.bitstream_restriction = true;
            s.num_reorder_frames = reorder.min(16);
        }
        Some(s)
    }

    fn reorder(&self) -> usize {
        if self.bitstream_restriction { self.num_reorder_frames as usize } else { 0 }
    }
}

fn hrd(g: &mut Bits) -> Option<()> {
    let n = g.ue()? + 1;
    if n > 32 {
        return None;
    }
    g.skip(8)?;
    for _ in 0..n {
        g.ue()?;
        g.ue()?;
        g.skip(1)?;
    }
    g.skip(20)
}

/// sps_max_num_reorder_pics[max_sub_layers - 1] of the first SPS in an hvcC.
fn hevc_reorder(hvcc: &[u8]) -> Option<usize> {
    if hvcc.len() < 23 || hvcc[0] != 1 {
        return None;
    }
    let n = hvcc[22] as usize;
    let mut pos = 23;
    for _ in 0..n {
        let ty = *hvcc.get(pos)? & 0x3f;
        let count = u16::from_be_bytes([*hvcc.get(pos + 1)?, *hvcc.get(pos + 2)?]) as usize;
        pos += 3;
        for _ in 0..count {
            let len = u16::from_be_bytes([*hvcc.get(pos)?, *hvcc.get(pos + 1)?]) as usize;
            let nal = hvcc.get(pos + 2..pos + 2 + len)?;
            pos += 2 + len;
            if ty == 33 {
                return hevc_sps_reorder(nal);
            }
        }
    }
    None
}

fn hevc_sps_reorder(nal: &[u8]) -> Option<usize> {
    let d = rbsp(nal, 2);
    let g = &mut Bits { d: &d, pos: 0 };
    g.skip(4)?;
    let max_sub_layers = g.bits(3)? as usize + 1;
    g.skip(1)?;
    // profile_tier_level
    g.skip(96)?;
    let mut sub_profile = [false; 8];
    let mut sub_level = [false; 8];
    for i in 0..max_sub_layers - 1 {
        sub_profile[i] = g.bit()? != 0;
        sub_level[i] = g.bit()? != 0;
    }
    if max_sub_layers > 1 {
        for _ in max_sub_layers - 1..8 {
            g.skip(2)?;
        }
    }
    for i in 0..max_sub_layers - 1 {
        if sub_profile[i] {
            g.skip(88)?;
        }
        if sub_level[i] {
            g.skip(8)?;
        }
    }
    g.ue()?;
    if g.ue()? == 3 {
        g.skip(1)?;
    }
    g.ue()?;
    g.ue()?;
    if g.bit()? != 0 {
        for _ in 0..4 {
            g.ue()?;
        }
    }
    g.ue()?;
    g.ue()?;
    g.ue()?;
    let present = g.bit()? != 0;
    let mut reorder = 0;
    let first = if present { 0 } else { max_sub_layers - 1 };
    for _ in first..max_sub_layers {
        let dec = g.ue()? + 1;
        let mut r = g.ue()?;
        g.ue()?;
        if r > dec - 1 {
            r = dec - 1;
        }
        reorder = r as usize;
    }
    Some(reorder.min(MAX_REORDER_DELAY))
}

#[cfg(test)]
#[path = "remux_tests.rs"]
mod tests;
