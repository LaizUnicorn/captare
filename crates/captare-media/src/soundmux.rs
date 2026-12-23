//! Adding the recorded sound to a finished screen recording: what Captare's WASAPI recorder
//! ran ffmpeg for (crates/captare-capture/src/record/wasapi.rs `mux`):
//!
//! `ffmpeg -i video [-f fmt -ar rate -ac ch -i raw]... [-filter_complex amix=inputs=N:
//! duration=longest:normalize=0] -map 0:v -map <sound> -c:v copy -c:a aac -b:a 160k |
//! -c:a libopus -b:a 128k [-movflags +faststart] -shortest output`.
//!
//! Follows FFmpeg's libavfilter/avfiltergraph.c (`query_formats`, `reduce_formats`,
//! `swap_sample_fmts` / `swap_samplerates` / `swap_channel_layouts`, `pick_formats`) and
//! formats.c (the list mergers) for the format negotiation of the filter graph fftools
//! builds (fftools/ffmpeg_filter.c: `abuffer` per input, `anull` or `amix`, the encoder's
//! `aformat`, `abuffersink`; af_aresample.c, af_aformat.c, buffersrc.c, buffersink.c
//! `query_formats`), libswresample/swresample.c (`swr_init`'s internal sample format,
//! `resample_first`), audioconvert.c and rematrix.c + rematrix_template.c (`build_matrix`
//! for the default layouts of 1-8 channels, `swri_rematrix`) for the inserted converters,
//! libavutil/channel_layout.c (`av_channel_layout_default`), libavfilter/af_amix.c (normalize=0 mixing),
//! libavformat/pcmdec.c + libavcodec/pcm.c (the raw inputs), fftools/sync_queue.c (`-shortest`:
//! the muxer's sync queue), fftools/ffmpeg_mux.c (`mux_fixup_ts` for the encoded sound) and
//! fftools/ffmpeg_mux_init.c (`setup_sync_queues`, the encoder tag). The copied video goes
//! through the same steps as in crate::remux; the sample rate conversion is
//! crate::audio::resample, the AAC encoder crate::audio::aac, Opus libopus
//! (captare-codecs, `worker` builds only).
//!
//! Rust port of FFmpeg (LGPL-2.1-or-later), see NOTICE.

use std::collections::VecDeque;
use std::fs::File;
use std::io::{BufReader, BufWriter, Read};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{Context, Result, bail, ensure};

use crate::audio::aac::AacEncoder;
use crate::audio::resample::Resampler;
use crate::mux::mkv::{MkvOptions, MkvTrackOptions, MkvWriter};
use crate::mux::mp4::{Mp4Options, Mp4TrackOptions, Mp4Writer, PacketExtra};
use crate::remux::{
    AV_TIME_BASE, CopyStream, DTS_ERROR_THRESHOLD, Input, Interleaver, MS, NegTs, OutKind, OutPkt, Pkt, StreamInfo, US, mux_fixup, out_kind, reduce,
    set_encoder, write_mkv,
};
use crate::types::{Codec, Packet, Rational, Track, TrackKind, rescale_q};

// ---------------------------------------------------------------------------------------
// Public API
// ---------------------------------------------------------------------------------------

/// The layout of a raw sound file's samples (all little-endian, interleaved), as WASAPI
/// recorded them: ffmpeg's `f32le`, `f64le`, `s16le`, `s24le` and `s32le`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SampleFormat {
    F32,
    F64,
    S16,
    S24,
    S32,
}

impl SampleFormat {
    /// The ffmpeg name (`-f`).
    pub fn name(self) -> &'static str {
        match self {
            SampleFormat::F32 => "f32le",
            SampleFormat::F64 => "f64le",
            SampleFormat::S16 => "s16le",
            SampleFormat::S24 => "s24le",
            SampleFormat::S32 => "s32le",
        }
    }

    /// From the ffmpeg name.
    pub fn from_name(s: &str) -> Option<SampleFormat> {
        Some(match s {
            "f32le" | "f32" => SampleFormat::F32,
            "f64le" | "f64" => SampleFormat::F64,
            "s16le" | "s16" => SampleFormat::S16,
            "s24le" | "s24" => SampleFormat::S24,
            "s32le" | "s32" => SampleFormat::S32,
            _ => return None,
        })
    }

    fn bytes(self) -> usize {
        match self {
            SampleFormat::S16 => 2,
            SampleFormat::S24 => 3,
            SampleFormat::F32 | SampleFormat::S32 => 4,
            SampleFormat::F64 => 8,
        }
    }

    /// The sample format libavcodec's PCM decoder gives (s24le decodes to s32).
    fn decoded(self) -> i32 {
        match self {
            SampleFormat::F32 => fmt::FLT,
            SampleFormat::F64 => fmt::DBL,
            SampleFormat::S16 => fmt::S16,
            SampleFormat::S24 | SampleFormat::S32 => fmt::S32,
        }
    }
}

/// One recorded sound track: a raw sample file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawTrack {
    pub path: PathBuf,
    pub format: SampleFormat,
    pub rate: u32,
    pub channels: u16,
}

/// The sound codec: `-c:a aac -b:a 160k` (MP4 / MKV) or `-c:a libopus -b:a 128k` (WebM).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sound {
    Aac160k,
    Opus128k,
}

/// `video` with `tracks` (mixed when there are several) encoded as its sound, written to
/// `output` (MP4, MKV or WebM by its extension), cut to the shorter of picture and sound
/// as `-shortest` cuts. `faststart` moves the MP4 index to the front. The video is copied;
/// nothing is held in memory beyond small queues. On error or cancellation no output is
/// left behind.
pub fn mux_sound(video: &Path, tracks: &[RawTrack], output: &Path, sound: Sound, faststart: bool, sound_only: bool, cancel: &AtomicBool) -> Result<()> {
    mux_sound_with(video, tracks, output, sound, faststart, cancel, &MuxOptions { sound_only, ..MuxOptions::default() })
}

/// Settings tests use to compare with `ffmpeg -fflags +bitexact`.
#[derive(Debug, Clone, Default)]
pub(crate) struct MuxOptions {
    /// `-fflags +bitexact`: no ©too, Matroska apps "Lavf", the sound's encoder tag
    /// "Lavc aac" / "Lavc libopus".
    pub bitexact: bool,
    /// Leave the pictures out: the file has the sound alone, as long as the video (MP4 / M4A).
    pub sound_only: bool,
}

pub(crate) fn mux_sound_with(video: &Path, tracks: &[RawTrack], output: &Path, sound: Sound, faststart: bool, cancel: &AtomicBool, o: &MuxOptions) -> Result<()> {
    ensure!(!tracks.is_empty(), "no sound track to add");
    for t in tracks {
        ensure!(t.rate > 0 && t.rate <= i32::MAX as u32, "{}: invalid sample rate {}", t.path.display(), t.rate);
        ensure!((1..=8).contains(&t.channels), "{}: {} channels are not supported", t.path.display(), t.channels);
        if same_file(&t.path, output) {
            bail!("{}: the output must not be a sound track", output.display());
        }
    }
    if same_file(video, output) {
        bail!("{}: the output must not be the video", output.display());
    }
    let kind = out_kind(output)?;
    ensure!(!o.sound_only || matches!(kind, OutKind::Mp4(_)), "{}: sound alone is written as M4A", output.display());
    // an existing file is only removed once this run has started writing it
    let mut created = false;
    let r = run(video, tracks, output, kind, sound, faststart, cancel, o, &mut created);
    if r.is_err() && created {
        let _ = std::fs::remove_file(output);
    }
    r
}

// ---------------------------------------------------------------------------------------
// Sample formats (libavutil/samplefmt.c)
// ---------------------------------------------------------------------------------------

mod fmt {
    pub const NONE: i32 = -1;
    pub const S16: i32 = 1;
    pub const S32: i32 = 2;
    pub const FLT: i32 = 3;
    pub const DBL: i32 = 4;
    pub const S16P: i32 = 6;
    pub const S32P: i32 = 7;
    pub const FLTP: i32 = 8;
    pub const DBLP: i32 = 9;
    /// `ff_all_formats(AVMEDIA_TYPE_AUDIO)`: every sample format in enum order.
    pub const ALL: [i32; 12] = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11];

    pub fn bytes(f: i32) -> i32 {
        match f {
            0 | 5 => 1,
            1 | 6 => 2,
            2 | 3 | 7 | 8 => 4,
            4 | 9 | 10 | 11 => 8,
            _ => 0,
        }
    }

    pub fn planar(f: i32) -> bool {
        matches!(f, 5..=9 | 11)
    }

    /// `av_get_packed_sample_fmt`.
    pub fn packed(f: i32) -> i32 {
        match f {
            5..=9 => f - 5,
            11 => 10,
            _ => f,
        }
    }

    /// `av_get_planar_sample_fmt`.
    pub fn planar_of(f: i32) -> i32 {
        match f {
            0..=4 => f + 5,
            10 => 11,
            _ => f,
        }
    }
}

// ---------------------------------------------------------------------------------------
// Format negotiation (libavfilter/avfiltergraph.c + formats.c), audio only
// ---------------------------------------------------------------------------------------

/// The kinds of lists, in `mergers_audio` order.
const LAYOUTS: usize = 0;
const RATES: usize = 1;
const FORMATS: usize = 2;

/// An `AVFilterFormats` (sample formats or rates; rates: empty = all) or an
/// `AVFilterChannelLayouts`. Channel layouts are FFmpeg's default layout for a channel
/// count (what the raw inputs get), so the count stands for the layout here.
#[derive(Debug, Clone)]
struct List {
    v: Vec<i64>,
    all_layouts: bool,
    all_counts: bool,
}

impl List {
    fn of(v: &[i64]) -> List {
        List { v: v.to_vec(), all_layouts: false, all_counts: false }
    }

    fn all_counts() -> List {
        List { v: Vec::new(), all_layouts: true, all_counts: true }
    }
}

#[derive(Debug, Clone, PartialEq)]
enum FilterKind {
    Abuffer { format: i32, rate: i32, channels: i64 },
    Anull,
    Amix,
    Aformat { formats: Vec<i32>, rates: Vec<i32> },
    Sink,
    Aresample,
}

#[derive(Debug, Clone)]
struct Filter {
    kind: FilterKind,
    inputs: Vec<usize>,
    outputs: Vec<usize>,
}

/// An `AVFilterLink`: `incfg` holds the source filter's lists, `outcfg` the destination's
/// (list ids into `Graph::lists`, shared as FFmpeg shares them by reference).
#[derive(Debug, Clone)]
struct Link {
    dst: usize,
    incfg: [Option<usize>; 3],
    outcfg: [Option<usize>; 3],
    format: i32,
    rate: i32,
    channels: i64,
}

struct Graph {
    filters: Vec<Filter>,
    links: Vec<Link>,
    lists: Vec<List>,
}

impl Graph {
    fn add_filter(&mut self, kind: FilterKind) -> usize {
        self.filters.push(Filter { kind, inputs: Vec::new(), outputs: Vec::new() });
        self.filters.len() - 1
    }

    fn link(&mut self, src: usize, dst: usize) -> usize {
        self.links.push(Link { dst, incfg: [None; 3], outcfg: [None; 3], format: fmt::NONE, rate: 0, channels: 0 });
        let l = self.links.len() - 1;
        self.filters[src].outputs.push(l);
        self.filters[dst].inputs.push(l);
        l
    }

    fn new_list(&mut self, l: List) -> usize {
        self.lists.push(l);
        self.lists.len() - 1
    }

    /// `ff_set_common_*`: one list for every pad of `f` that has none of this kind yet.
    fn set_common(&mut self, f: usize, kind: usize, l: List) {
        let id = self.new_list(l);
        for i in 0..self.filters[f].inputs.len() {
            let li = self.filters[f].inputs[i];
            if self.links[li].outcfg[kind].is_none() {
                self.links[li].outcfg[kind] = Some(id);
            }
        }
        for i in 0..self.filters[f].outputs.len() {
            let li = self.filters[f].outputs[i];
            if self.links[li].incfg[kind].is_none() {
                self.links[li].incfg[kind] = Some(id);
            }
        }
    }

    /// `filter_query_formats`: the filter's own query, then `ff_default_query_formats`.
    fn query(&mut self, f: usize) {
        match self.filters[f].kind.clone() {
            FilterKind::Abuffer { format, rate, channels } => {
                let l = self.filters[f].outputs[0];
                self.links[l].incfg[FORMATS] = Some(self.new_list(List::of(&[format as i64])));
                self.links[l].incfg[RATES] = Some(self.new_list(List::of(&[rate as i64])));
                self.links[l].incfg[LAYOUTS] = Some(self.new_list(List::of(&[channels])));
            }
            FilterKind::Amix => {
                self.set_common(f, FORMATS, List::of(&[fmt::FLT as i64, fmt::FLTP as i64, fmt::DBL as i64, fmt::DBLP as i64]));
            }
            FilterKind::Aformat { formats, rates } => {
                if !formats.is_empty() {
                    self.set_common(f, FORMATS, List::of(&formats.iter().map(|&x| x as i64).collect::<Vec<_>>()));
                }
                if !rates.is_empty() {
                    self.set_common(f, RATES, List::of(&rates.iter().map(|&x| x as i64).collect::<Vec<_>>()));
                }
            }
            FilterKind::Aresample => {
                let i = self.filters[f].inputs[0];
                let o = self.filters[f].outputs[0];
                let all: Vec<i64> = fmt::ALL.iter().map(|&x| x as i64).collect();
                self.links[i].outcfg[FORMATS] = Some(self.new_list(List::of(&all)));
                self.links[i].outcfg[RATES] = Some(self.new_list(List::of(&[])));
                self.links[i].outcfg[LAYOUTS] = Some(self.new_list(List::all_counts()));
                self.links[o].incfg[RATES] = Some(self.new_list(List::of(&[])));
                self.links[o].incfg[FORMATS] = Some(self.new_list(List::of(&all)));
                self.links[o].incfg[LAYOUTS] = Some(self.new_list(List::all_counts()));
            }
            FilterKind::Anull | FilterKind::Sink => {}
        }
        // ff_default_query_formats (the pads still without lists)
        let formats = match self.filters[f].kind {
            FilterKind::Amix => vec![fmt::FLT as i64, fmt::FLTP as i64, fmt::DBL as i64, fmt::DBLP as i64],
            _ => fmt::ALL.iter().map(|&x| x as i64).collect(),
        };
        self.set_common(f, FORMATS, List::of(&formats));
        self.set_common(f, LAYOUTS, List::all_counts());
        self.set_common(f, RATES, List::of(&[]));
    }

    fn refcount(&self, id: usize) -> usize {
        self.links.iter().map(|l| l.incfg.iter().chain(l.outcfg.iter()).filter(|x| **x == Some(id)).count()).sum()
    }

    /// `MERGE_REF(ret, a)`: every reference to `a` now points to `ret`.
    fn merge_ref(&mut self, ret: usize, a: usize) {
        for l in &mut self.links {
            for x in l.incfg.iter_mut().chain(l.outcfg.iter_mut()) {
                if *x == Some(a) {
                    *x = Some(ret);
                }
            }
        }
    }

    /// `MERGE_FORMATS` (sample formats: `empty_allowed` 0; sample rates: 1).
    fn merge_formats(&mut self, a: usize, b: usize, check: bool, empty_allowed: bool) -> bool {
        if a == b {
            return true;
        }
        let (mut a, mut b) = (a, b);
        let mut skip = false;
        if empty_allowed && (self.lists[a].v.is_empty() || self.lists[b].v.is_empty()) {
            if check {
                return true;
            }
            if self.lists[a].v.is_empty() {
                std::mem::swap(&mut a, &mut b);
            }
            skip = true;
        }
        if !skip {
            let common: Vec<i64> = self.lists[a].v.iter().copied().filter(|x| self.lists[b].v.contains(x)).collect();
            if common.is_empty() {
                return false;
            }
            if check {
                return true;
            }
            self.lists[a].v = common;
        }
        self.merge_ref(a, b);
        true
    }

    /// `merge_channel_layouts_internal`, for lists of known layouts (and the "all" lists).
    /// As in FFmpeg, a check against an "all" list already merges.
    fn merge_layouts(&mut self, a: usize, b: usize, check: bool) -> bool {
        if a == b {
            return true;
        }
        let (mut a, mut b) = (a, b);
        let all = |l: &List| l.all_layouts as u32 + l.all_counts as u32;
        let (mut a_all, mut b_all) = (all(&self.lists[a]), all(&self.lists[b]));
        if a_all < b_all {
            std::mem::swap(&mut a, &mut b);
            std::mem::swap(&mut a_all, &mut b_all);
        }
        if a_all > 0 {
            if a_all == 1 && b_all == 0 {
                // keep only the known layouts of b: all of them are known here
                if self.lists[b].v.is_empty() {
                    return false;
                }
            }
            self.merge_ref(b, a);
            return true;
        }
        let common: Vec<i64> = self.lists[a].v.iter().copied().filter(|x| self.lists[b].v.contains(x)).collect();
        if common.is_empty() {
            return false;
        }
        if check {
            return true;
        }
        if self.refcount(a) > self.refcount(b) {
            std::mem::swap(&mut a, &mut b);
        }
        self.merge_ref(b, a);
        self.lists[b].v = common;
        true
    }

    fn merge(&mut self, kind: usize, a: usize, b: usize, check: bool) -> bool {
        match kind {
            LAYOUTS => self.merge_layouts(a, b, check),
            RATES => self.merge_formats(a, b, check, true),
            _ => self.merge_formats(a, b, check, false),
        }
    }

    /// `avfilter_insert_filter(link, aresample, 0, 0)` and its query.
    fn insert_aresample(&mut self, li: usize) -> usize {
        let f = self.add_filter(FilterKind::Aresample);
        let old_dst = self.links[li].dst;
        let pad = self.filters[old_dst].inputs.iter().position(|&x| x == li).unwrap_or(0);
        self.links.push(Link { dst: old_dst, incfg: [None; 3], outcfg: [None; 3], format: fmt::NONE, rate: 0, channels: 0 });
        let nl = self.links.len() - 1;
        self.filters[old_dst].inputs[pad] = nl;
        self.filters[f].outputs.push(nl);
        self.filters[f].inputs.push(li);
        self.links[li].dst = f;
        self.links[nl].outcfg = self.links[li].outcfg;
        self.links[li].outcfg = [None; 3];
        self.query(f);
        f
    }

    /// `query_formats`: every filter's lists, merged along the links, with `aresample`
    /// inserted where they cannot be.
    fn query_formats(&mut self) -> Result<()> {
        for f in 0..self.filters.len() {
            self.query(f);
        }
        'retry: loop {
            for f in 0..self.filters.len() {
                for j in 0..self.filters[f].inputs.len() {
                    let li = self.filters[f].inputs[j];
                    let mut conv = false;
                    for kind in [LAYOUTS, RATES, FORMATS] {
                        if let (Some(a), Some(b)) = (self.links[li].incfg[kind], self.links[li].outcfg[kind])
                            && a != b
                            && !self.merge(kind, a, b, true)
                        {
                            conv = true;
                        }
                    }
                    if !conv {
                        for kind in [LAYOUTS, RATES, FORMATS] {
                            if let (Some(a), Some(b)) = (self.links[li].incfg[kind], self.links[li].outcfg[kind])
                                && a != b
                                && !conv
                                && !self.merge(kind, a, b, false)
                            {
                                conv = true;
                            }
                        }
                    }
                    if conv {
                        let c = self.insert_aresample(li);
                        let (inl, outl) = (self.filters[c].inputs[0], self.filters[c].outputs[0]);
                        for kind in [LAYOUTS, RATES, FORMATS] {
                            for l in [inl, outl] {
                                let (a, b) = (self.links[l].incfg[kind], self.links[l].outcfg[kind]);
                                let ok = match (a, b) {
                                    (Some(a), Some(b)) => self.merge(kind, a, b, false),
                                    _ => false,
                                };
                                ensure!(ok, "Impossible to convert between the formats supported by the filters");
                            }
                        }
                        continue 'retry;
                    }
                }
            }
            return Ok(());
        }
    }

    fn list(&self, id: Option<usize>) -> &List {
        &self.lists[id.expect("negotiated list")]
    }

    /// `reduce_formats_on_filter`.
    fn reduce_on(&mut self, f: usize) -> bool {
        let mut ret = false;
        for kind in [FORMATS, RATES] {
            for i in 0..self.filters[f].inputs.len() {
                let li = self.filters[f].inputs[i];
                let Some(lid) = self.links[li].outcfg[kind] else { continue };
                if self.lists[lid].v.len() != 1 {
                    continue;
                }
                let v = self.lists[lid].v[0];
                for j in 0..self.filters[f].outputs.len() {
                    let lo = self.filters[f].outputs[j];
                    let oid = self.links[lo].incfg[kind].expect("negotiated list");
                    if self.lists[oid].v.len() == 1 {
                        continue;
                    }
                    if self.lists[oid].v.is_empty() {
                        self.lists[oid].v.push(v);
                        ret = true;
                        break;
                    }
                    if self.lists[oid].v.contains(&v) {
                        self.lists[oid].v = vec![v];
                        ret = true;
                    }
                }
            }
        }
        for i in 0..self.filters[f].inputs.len() {
            let li = self.filters[f].inputs[i];
            let Some(lid) = self.links[li].outcfg[LAYOUTS] else { continue };
            if self.lists[lid].v.len() != 1 {
                continue;
            }
            let v = self.lists[lid].v[0];
            for j in 0..self.filters[f].outputs.len() {
                let lo = self.filters[f].outputs[j];
                let oid = self.links[lo].incfg[LAYOUTS].expect("negotiated list");
                let o = &mut self.lists[oid];
                if o.v.len() == 1 {
                    continue;
                }
                if o.all_layouts {
                    o.all_layouts = false;
                    o.all_counts = false;
                    o.v.push(v);
                    ret = true;
                    break;
                }
                if o.v.contains(&v) {
                    o.v = vec![v];
                    ret = true;
                }
            }
        }
        ret
    }

    /// `swap_sample_fmts_on_filter`.
    fn swap_formats_on(&mut self, f: usize) {
        let Some(li) = self.filters[f].inputs.iter().copied().find(|&l| self.list(self.links[l].outcfg[FORMATS]).v.len() == 1) else { return };
        let format = self.list(self.links[li].outcfg[FORMATS]).v[0] as i32;
        let bps = fmt::bytes(format);
        for j in 0..self.filters[f].outputs.len() {
            let lo = self.filters[f].outputs[j];
            let oid = self.links[lo].incfg[FORMATS].expect("negotiated list");
            let o = &mut self.lists[oid].v;
            if o.len() < 2 {
                continue;
            }
            let mut best = None;
            let mut best_score = i32::MIN;
            for (k, &of) in o.iter().enumerate() {
                let of = of as i32;
                let obps = fmt::bytes(of);
                if fmt::packed(of) == format || fmt::planar_of(of) == format {
                    best = Some(k);
                    break;
                }
                if bps == 4 && obps == 8 {
                    best = Some(k);
                    break;
                }
                let mut score = -(obps - bps).abs();
                if obps >= bps {
                    score += i32::MAX / 2;
                }
                if score > best_score {
                    best_score = score;
                    best = Some(k);
                }
            }
            if let Some(b) = best {
                o.swap(0, b);
            }
        }
    }

    /// `swap_samplerates_on_filter`.
    fn swap_rates_on(&mut self, f: usize) {
        let Some(li) = self.filters[f].inputs.iter().copied().find(|&l| self.list(self.links[l].outcfg[RATES]).v.len() == 1) else { return };
        let rate = self.list(self.links[li].outcfg[RATES]).v[0];
        for j in 0..self.filters[f].outputs.len() {
            let lo = self.filters[f].outputs[j];
            let oid = self.links[lo].incfg[RATES].expect("negotiated list");
            let o = &mut self.lists[oid].v;
            if o.len() < 2 {
                continue;
            }
            let mut best = 0;
            let mut best_diff = i64::MAX;
            for (k, &r) in o.iter().enumerate() {
                let d = (rate - r).abs();
                if d < best_diff {
                    best_diff = d;
                    best = k;
                }
            }
            o.swap(0, best);
        }
    }

    /// `swap_channel_layouts_on_filter`: with the default layouts used here a list of two
    /// or more layouts never reaches this point; the same channel count is preferred.
    fn swap_layouts_on(&mut self, f: usize) {
        let Some(li) = self.filters[f].inputs.iter().copied().find(|&l| self.list(self.links[l].outcfg[LAYOUTS]).v.len() == 1) else { return };
        let ch = self.list(self.links[li].outcfg[LAYOUTS]).v[0];
        for j in 0..self.filters[f].outputs.len() {
            let lo = self.filters[f].outputs[j];
            let oid = self.links[lo].incfg[LAYOUTS].expect("negotiated list");
            let o = &mut self.lists[oid].v;
            if o.len() >= 2
                && let Some(k) = o.iter().position(|&c| c == ch)
            {
                o.swap(0, k);
            }
        }
    }

    /// `pick_format`.
    fn pick(&mut self, li: usize, reference: Option<usize>) -> Result<()> {
        let Some(fid) = self.links[li].incfg[FORMATS] else { return Ok(()) };
        if let Some(r) = reference {
            let src = self.links[r].format;
            let mut best = fmt::NONE;
            for &p in &self.lists[fid].v {
                best = best_fmt_of_2(best, p as i32, src);
            }
            self.lists[fid].v[0] = best as i64;
        }
        self.lists[fid].v.truncate(1);
        self.links[li].format = self.lists[fid].v[0] as i32;
        let rid = self.links[li].incfg[RATES].context("Cannot select sample rate")?;
        ensure!(!self.lists[rid].v.is_empty(), "Cannot select sample rate for the link");
        self.lists[rid].v.truncate(1);
        self.links[li].rate = self.lists[rid].v[0] as i32;
        let cid = self.links[li].incfg[LAYOUTS].context("Cannot select channel layout")?;
        ensure!(!self.lists[cid].all_layouts && !self.lists[cid].v.is_empty(), "Cannot select channel layout for the link");
        self.lists[cid].v.truncate(1);
        self.links[li].channels = self.lists[cid].v[0];
        self.links[li].incfg = [None; 3];
        self.links[li].outcfg = [None; 3];
        Ok(())
    }

    /// `pick_formats`.
    fn pick_formats(&mut self) -> Result<()> {
        loop {
            let mut change = false;
            for f in 0..self.filters.len() {
                for j in 0..self.filters[f].inputs.len() {
                    let l = self.filters[f].inputs[j];
                    if self.links[l].incfg[FORMATS].is_some_and(|id| self.lists[id].v.len() == 1) {
                        self.pick(l, None)?;
                        change = true;
                    }
                }
                for j in 0..self.filters[f].outputs.len() {
                    let l = self.filters[f].outputs[j];
                    if self.links[l].incfg[FORMATS].is_some_and(|id| self.lists[id].v.len() == 1) {
                        self.pick(l, None)?;
                        change = true;
                    }
                }
                if !self.filters[f].inputs.is_empty() && !self.filters[f].outputs.is_empty() && self.links[self.filters[f].inputs[0]].format >= 0 {
                    for j in 0..self.filters[f].outputs.len() {
                        let l = self.filters[f].outputs[j];
                        if self.links[l].format < 0 {
                            let r = self.filters[f].inputs[0];
                            self.pick(l, Some(r))?;
                            change = true;
                        }
                    }
                }
            }
            if !change {
                break;
            }
        }
        for f in 0..self.filters.len() {
            for j in 0..self.filters[f].inputs.len() {
                let l = self.filters[f].inputs[j];
                self.pick(l, None)?;
            }
            for j in 0..self.filters[f].outputs.len() {
                let l = self.filters[f].outputs[j];
                self.pick(l, None)?;
            }
        }
        Ok(())
    }

    /// `graph_config_formats`.
    fn config_formats(&mut self) -> Result<()> {
        self.query_formats()?;
        loop {
            let mut reduced = false;
            for f in 0..self.filters.len() {
                reduced |= self.reduce_on(f);
            }
            if !reduced {
                break;
            }
        }
        for f in 0..self.filters.len() {
            self.swap_formats_on(f);
        }
        for f in 0..self.filters.len() {
            self.swap_rates_on(f);
        }
        for f in 0..self.filters.len() {
            self.swap_layouts_on(f);
        }
        self.pick_formats()
    }
}

/// `get_fmt_score`.
fn fmt_score(dst: i32, src: i32) -> i32 {
    let mut score = 0;
    if fmt::planar(dst) != fmt::planar(src) {
        score += 1;
    }
    let (db, sb) = (fmt::bytes(dst), fmt::bytes(src));
    if db < sb {
        score += 100 * (sb - db);
    } else {
        score += 10 * (db - sb);
    }
    if fmt::packed(dst) == fmt::S32 && fmt::packed(src) == fmt::FLT {
        score += 20;
    }
    if fmt::packed(dst) == fmt::FLT && fmt::packed(src) == fmt::S32 {
        score += 2;
    }
    score
}

/// `find_best_sample_fmt_of_2`.
fn best_fmt_of_2(a: i32, b: i32, src: i32) -> i32 {
    if fmt_score(a, src) < fmt_score(b, src) { a } else { b }
}

/// One format, rate and channel count on a link.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct AudioFmt {
    pub format: i32,
    pub rate: u32,
    pub channels: usize,
}

/// What the negotiated graph does: per input the converters (inserted `aresample`s) up to
/// the mixing point, whether it mixes (`amix`) or passes one input on (`anull`), the
/// converters after it, and the encoder's input.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Plan {
    pub inputs: Vec<Vec<(AudioFmt, AudioFmt)>>,
    /// The mix's format (None: one input, `anull`).
    pub mix: Option<AudioFmt>,
    pub post: Vec<(AudioFmt, AudioFmt)>,
    pub encoder: AudioFmt,
}

/// The encoder's `aformat` lists (fftools `choose_sample_fmts` / `choose_sample_rates`; no
/// channel layouts: neither encoder lists any).
fn encoder_lists(sound: Sound) -> (Vec<i32>, Vec<i32>) {
    match sound {
        // aacenc.c: fltp, ff_mpeg4audio_sample_rates
        Sound::Aac160k => (vec![fmt::FLTP], vec![96000, 88200, 64000, 48000, 44100, 32000, 24000, 22050, 16000, 12000, 11025, 8000, 7350]),
        // libopusenc.c
        Sound::Opus128k => (vec![fmt::S16, fmt::FLT], vec![48000, 24000, 16000, 12000, 8000]),
    }
}

/// Builds fftools' filter graph for the inputs and negotiates its formats.
pub(crate) fn negotiate(inputs: &[(i32, u32, usize)], sound: Sound) -> Result<Plan> {
    let mut g = Graph { filters: Vec::new(), links: Vec::new(), lists: Vec::new() };
    // filter order as fftools creates them: the parsed graph, the inputs, the sink, aformat
    let mid = g.add_filter(if inputs.len() > 1 { FilterKind::Amix } else { FilterKind::Anull });
    let srcs: Vec<usize> = inputs.iter().map(|&(format, rate, ch)| g.add_filter(FilterKind::Abuffer { format, rate: rate as i32, channels: ch as i64 })).collect();
    let sink = g.add_filter(FilterKind::Sink);
    let (formats, rates) = encoder_lists(sound);
    let af = g.add_filter(FilterKind::Aformat { formats, rates });
    for &s in &srcs {
        g.link(s, mid);
    }
    g.link(mid, af);
    g.link(af, sink);
    g.config_formats()?;
    let at = |l: &Link| AudioFmt { format: l.format, rate: l.rate as u32, channels: l.channels as usize };
    let mut plan_inputs = Vec::new();
    for &s in &srcs {
        let mut chain = Vec::new();
        let mut l = g.filters[s].outputs[0];
        while g.filters[g.links[l].dst].kind == FilterKind::Aresample {
            let next = g.filters[g.links[l].dst].outputs[0];
            chain.push((at(&g.links[l]), at(&g.links[next])));
            l = next;
        }
        ensure!(g.links[l].dst == mid, "unexpected filter graph");
        plan_inputs.push(chain);
    }
    let mut post = Vec::new();
    let mut l = g.filters[mid].outputs[0];
    let mix = (inputs.len() > 1).then(|| at(&g.links[l]));
    loop {
        let d = g.links[l].dst;
        match g.filters[d].kind {
            FilterKind::Aresample => {
                let next = g.filters[d].outputs[0];
                post.push((at(&g.links[l]), at(&g.links[next])));
                l = next;
            }
            FilterKind::Aformat { .. } => l = g.filters[d].outputs[0],
            FilterKind::Sink => break,
            _ => bail!("unexpected filter graph"),
        }
    }
    Ok(Plan { inputs: plan_inputs, mix, post, encoder: at(&g.links[l]) })
}

// ---------------------------------------------------------------------------------------
// Samples and the converters (libswresample)
// ---------------------------------------------------------------------------------------

/// Interleaved samples in one of the sample formats used here.
#[derive(Debug, Clone, PartialEq)]
enum Samples {
    F32(Vec<f32>),
    F64(Vec<f64>),
    I16(Vec<i16>),
    I32(Vec<i32>),
}

impl Samples {
    fn empty_like(format: i32) -> Samples {
        match fmt::packed(format) {
            fmt::DBL => Samples::F64(Vec::new()),
            fmt::S16 => Samples::I16(Vec::new()),
            fmt::S32 => Samples::I32(Vec::new()),
            _ => Samples::F32(Vec::new()),
        }
    }

    fn len(&self) -> usize {
        match self {
            Samples::F32(v) => v.len(),
            Samples::F64(v) => v.len(),
            Samples::I16(v) => v.len(),
            Samples::I32(v) => v.len(),
        }
    }

    fn append(&mut self, other: Samples) {
        match (self, other) {
            (Samples::F32(a), Samples::F32(b)) => a.extend(b),
            (Samples::F64(a), Samples::F64(b)) => a.extend(b),
            (Samples::I16(a), Samples::I16(b)) => a.extend(b),
            (Samples::I32(a), Samples::I32(b)) => a.extend(b),
            _ => unreachable!("mixed sample formats"),
        }
    }
}

/// `int_sample_fmt` as `swr_init` chooses it; `mixing`: the matrix does more than pick
/// channels (`swri_rematrix_build`).
fn swr_internal(i: AudioFmt, o: AudioFmt, mixing: bool) -> i32 {
    let (ib, ob) = (fmt::bytes(i.format), fmt::bytes(o.format));
    let same_rate = i.rate == o.rate;
    if (ib <= 2 && ob <= 2 && same_rate) || ib + ob <= 3 || (ib <= 2 && !mixing && same_rate) {
        fmt::S16P
    } else if fmt::planar_of(i.format) == fmt::S32P && fmt::planar_of(o.format) == fmt::S32P && !mixing && same_rate {
        fmt::S32P
    } else if ib <= 4 {
        fmt::FLTP
    } else {
        fmt::DBLP
    }
}

// libavutil/channel_layout.h channel bits
const FL: u32 = 0;
const FR: u32 = 1;
const FC: u32 = 2;
const LFE: u32 = 3;
const BL: u32 = 4;
const BR: u32 = 5;
const FLC: u32 = 6;
const FRC: u32 = 7;
const BC: u32 = 8;
const SL: u32 = 9;
const SR: u32 = 10;
const fn bit(c: u32) -> u64 {
    1 << c
}
const STEREO: u64 = bit(FL) | bit(FR);

/// `av_channel_layout_default`: the first layout of `channel_layout_map` with that many
/// channels (mono, stereo, 2.1, 4.0, 5.0(back), 5.1(back), 6.1, 7.1), as a native-order mask.
pub(crate) fn default_layout(channels: usize) -> Option<u64> {
    Some(match channels {
        1 => bit(FC),
        2 => STEREO,
        3 => STEREO | bit(LFE),
        4 => STEREO | bit(FC) | bit(BC),
        5 => STEREO | bit(FC) | bit(BL) | bit(BR),
        6 => STEREO | bit(FC) | bit(LFE) | bit(BL) | bit(BR),
        7 => STEREO | bit(FC) | bit(LFE) | bit(BC) | bit(SL) | bit(SR),
        8 => STEREO | bit(FC) | bit(LFE) | bit(BL) | bit(BR) | bit(SL) | bit(SR),
        _ => return None,
    })
}

/// FFmpeg's name for the default layout.
fn layout_name(channels: usize) -> &'static str {
    ["mono", "stereo", "2.1", "4.0", "5.0", "5.1", "6.1", "7.1"].get(channels.wrapping_sub(1)).copied().unwrap_or("?")
}

/// `av_channel_layout_index_from_channel` for a native layout.
fn index_of(mask: u64, c: u32) -> Option<usize> {
    (mask & bit(c) != 0).then(|| (mask & (bit(c) - 1)).count_ones() as usize)
}

/// rematrix.c `build_matrix` for the default layouts above (no matrix encoding; the height
/// channels, LFE2 and the stereo downmix pair never occur), with swresample's defaults:
/// clev = slev = -3 dB and lfe_mix_level = 0 (stored as float), rematrix_volume 1, maxval
/// INT_MAX for float output and 1 for integer output (`auto_matrix`). Returns [out][in].
fn build_matrix(in_mask: u64, out_mask: u64, int_out: bool) -> Vec<Vec<f64>> {
    let clev = std::f32::consts::FRAC_1_SQRT_2 as f64;
    let slev = clev;
    let lfe_mix = 0.0f32 as f64;
    let s12 = std::f64::consts::FRAC_1_SQRT_2;
    const N: usize = 11;
    let mut m = [[0f64; N]; N];
    let unacc = in_mask & !out_mask;
    let (u, i, o) = (|c: u32| unacc & bit(c) != 0, |c: u32| in_mask & bit(c) != 0, |c: u32| out_mask & bit(c) != 0);
    for (c, row) in m.iter_mut().enumerate() {
        if in_mask & out_mask & bit(c as u32) != 0 {
            row[c] = 1.0;
        }
    }
    let (fl, fr, fc, lfe, bl, br, flc, frc, bc, sl, sr) =
        (FL as usize, FR as usize, FC as usize, LFE as usize, BL as usize, BR as usize, FLC as usize, FRC as usize, BC as usize, SL as usize, SR as usize);
    if u(FC) {
        // out has FL and FR here (every layout without FC has them)
        if in_mask & STEREO != 0 {
            m[fl][fc] += clev;
            m[fr][fc] += clev;
        } else {
            m[fl][fc] += s12;
            m[fr][fc] += s12;
        }
    }
    if unacc & STEREO != 0 {
        m[fc][fl] += s12;
        m[fc][fr] += s12;
        if i(FC) {
            m[fc][fc] = clev * 2f64.sqrt();
        }
    }
    if u(BC) {
        if o(BL) {
            m[bl][bc] += s12;
            m[br][bc] += s12;
        } else if o(SL) {
            m[sl][bc] += s12;
            m[sr][bc] += s12;
        } else if o(FL) {
            m[fl][bc] += slev * s12;
            m[fr][bc] += slev * s12;
        } else if o(FC) {
            m[fc][bc] += slev * s12;
        }
    }
    if u(BL) {
        if o(BC) {
            m[bc][bl] += s12;
            m[bc][br] += s12;
        } else if o(SL) {
            if i(SL) {
                m[sl][bl] += s12;
                m[sr][br] += s12;
            } else {
                m[sl][bl] += 1.0;
                m[sr][br] += 1.0;
            }
        } else if o(FL) {
            m[fl][bl] += slev;
            m[fr][br] += slev;
        } else if o(FC) {
            m[fc][bl] += slev * s12;
            m[fc][br] += slev * s12;
        }
    }
    if u(SL) {
        if o(BL) {
            if i(BL) {
                m[bl][sl] += s12;
                m[br][sr] += s12;
            } else {
                m[bl][sl] += 1.0;
                m[br][sr] += 1.0;
            }
        } else if o(BC) {
            m[bc][sl] += s12;
            m[bc][sr] += s12;
        } else if o(FL) {
            m[fl][sl] += slev;
            m[fr][sr] += slev;
        } else if o(FC) {
            m[fc][sl] += slev * s12;
            m[fc][sr] += slev * s12;
        }
    }
    if u(FLC) {
        if o(FL) {
            m[fl][flc] += 1.0;
            m[fr][frc] += 1.0;
        } else if o(FC) {
            m[fc][flc] += s12;
            m[fc][frc] += s12;
        }
    }
    if u(LFE) {
        if o(FC) {
            m[fc][lfe] += lfe_mix;
        } else if o(FL) {
            m[fl][lfe] += lfe_mix * s12;
            m[fr][lfe] += lfe_mix * s12;
        }
    }
    let (nin, nout) = (in_mask.count_ones() as usize, out_mask.count_ones() as usize);
    let mut out = vec![vec![0f64; nin]; nout];
    let mut maxcoef = 0f64;
    for oc in 0..N as u32 {
        let Some(oi) = index_of(out_mask, oc) else { continue };
        let mut sum = 0.0;
        for ic in 0..N as u32 {
            let Some(ii) = index_of(in_mask, ic) else { continue };
            out[oi][ii] = m[oc as usize][ic as usize];
            sum += out[oi][ii].abs();
        }
        maxcoef = maxcoef.max(sum);
    }
    let maxval = if int_out { 1.0 } else { i32::MAX as f64 };
    if maxcoef > maxval {
        maxcoef /= maxval;
        for row in &mut out {
            for v in row.iter_mut() {
                *v /= maxcoef;
            }
        }
    }
    out
}

/// How rematrix.c applies the matrix (`swri_rematrix`, the `mix6to2` / `mix8to2` shortcuts of
/// rematrix_template.c, and per output channel: nothing, one source, two sources, or the
/// general sum; the x86 SIMD versions compute the same).
struct Matrix {
    m: Vec<Vec<f64>>,
    nin: usize,
    /// The input channels each output channel takes (`matrix_ch`).
    src: Vec<Vec<usize>>,
    /// `mix6to2` (6) or `mix8to2` (8).
    any: Option<usize>,
}

impl Matrix {
    fn new(in_ch: usize, out_ch: usize, int_out: bool) -> Result<Matrix> {
        let (Some(im), Some(om)) = (default_layout(in_ch), default_layout(out_ch)) else { bail!("{in_ch} or {out_ch} channels are not supported") };
        let m = build_matrix(im, om, int_out);
        let src = m.iter().map(|row| (0..in_ch).filter(|&j| row[j] != 0.0).collect()).collect();
        let z = |o: usize, i: usize| m[o][i] == 0.0;
        let any = if out_ch == 2 && (in_ch == 6 || in_ch == 8) && m[0][2] == m[1][2] && m[0][3] == m[1][3] && z(0, 1) && z(0, 5) && z(1, 0) && z(1, 4) {
            if in_ch == 6 {
                Some(6)
            } else if z(0, 7) && z(1, 6) {
                Some(8)
            } else {
                None
            }
        } else {
            None
        };
        Ok(Matrix { m, nin: in_ch, src, any })
    }

    /// `swri_rematrix_build`'s answer: more than a pick of channels.
    fn mixing(&self) -> bool {
        self.m.iter().any(|row| {
            let mut sources = 0;
            row.iter().any(|&c| {
                if c == 0.0 {
                    return false;
                }
                sources += 1;
                c != 1.0 || sources > 1
            })
        })
    }

    fn apply_f32(&self, x: &[f32]) -> Vec<f32> {
        let (nin, nout) = (self.nin, self.m.len());
        let frames = x.len() / nin;
        let mut out = vec![0f32; frames * nout];
        let c = |o: usize, i: usize| self.m[o][i] as f32;
        if let Some(n) = self.any {
            for (f, o) in x.chunks_exact(nin).zip(out.as_chunks_mut::<2>().0.iter_mut()) {
                let t = f[2] * c(0, 2) + f[3] * c(0, 3);
                if n == 6 {
                    o[0] = t + f[0] * c(0, 0) + f[4] * c(0, 4);
                    o[1] = t + f[1] * c(1, 1) + f[5] * c(1, 5);
                } else {
                    o[0] = t + f[0] * c(0, 0) + f[4] * c(0, 4) + f[6] * c(0, 6);
                    o[1] = t + f[1] * c(1, 1) + f[5] * c(1, 5) + f[7] * c(1, 7);
                }
            }
            return out;
        }
        for (oc, src) in self.src.iter().enumerate() {
            match src.as_slice() {
                [] => {}
                &[a] => {
                    let ca = c(oc, a);
                    let one = self.m[oc][a] == 1.0;
                    for k in 0..frames {
                        out[k * nout + oc] = if one { x[k * nin + a] } else { ca * x[k * nin + a] };
                    }
                }
                &[a, b] => {
                    let (ca, cb) = (c(oc, a), c(oc, b));
                    for k in 0..frames {
                        out[k * nout + oc] = ca * x[k * nin + a] + cb * x[k * nin + b];
                    }
                }
                many => {
                    for k in 0..frames {
                        let mut v = 0f32;
                        for &j in many {
                            v += x[k * nin + j] * c(oc, j);
                        }
                        out[k * nout + oc] = v;
                    }
                }
            }
        }
        out
    }

    fn apply_f64(&self, x: &[f64]) -> Vec<f64> {
        let (nin, nout) = (self.nin, self.m.len());
        let frames = x.len() / nin;
        let mut out = vec![0f64; frames * nout];
        let c = |o: usize, i: usize| self.m[o][i];
        if let Some(n) = self.any {
            for (f, o) in x.chunks_exact(nin).zip(out.as_chunks_mut::<2>().0.iter_mut()) {
                let t = f[2] * c(0, 2) + f[3] * c(0, 3);
                if n == 6 {
                    o[0] = t + f[0] * c(0, 0) + f[4] * c(0, 4);
                    o[1] = t + f[1] * c(1, 1) + f[5] * c(1, 5);
                } else {
                    o[0] = t + f[0] * c(0, 0) + f[4] * c(0, 4) + f[6] * c(0, 6);
                    o[1] = t + f[1] * c(1, 1) + f[5] * c(1, 5) + f[7] * c(1, 7);
                }
            }
            return out;
        }
        for (oc, src) in self.src.iter().enumerate() {
            match src.as_slice() {
                [] => {}
                &[a] => {
                    let ca = c(oc, a);
                    for k in 0..frames {
                        out[k * nout + oc] = if ca == 1.0 { x[k * nin + a] } else { ca * x[k * nin + a] };
                    }
                }
                &[a, b] => {
                    let (ca, cb) = (c(oc, a), c(oc, b));
                    for k in 0..frames {
                        out[k * nout + oc] = ca * x[k * nin + a] + cb * x[k * nin + b];
                    }
                }
                many => {
                    for k in 0..frames {
                        let mut v = 0f64;
                        for &j in many {
                            v += x[k * nin + j] * c(oc, j);
                        }
                        out[k * nout + oc] = v;
                    }
                }
            }
        }
        out
    }

    /// A matrix that only picks channels (not `mixing`), on integer samples.
    fn pick<T: Copy + Default>(&self, x: &[T]) -> Vec<T> {
        let (nin, nout) = (self.nin, self.m.len());
        let frames = x.len() / nin;
        let mut out = vec![T::default(); frames * nout];
        for (oc, src) in self.src.iter().enumerate() {
            if let Some(&a) = src.first() {
                for k in 0..frames {
                    out[k * nout + oc] = x[k * nin + a];
                }
            }
        }
        out
    }
}

/// An `aresample` with swresample's defaults: input conversion to the internal format,
/// rematrixing, resampling (crate::audio::resample, in float), output conversion.
struct Converter {
    o: AudioFmt,
    internal: i32,
    resample_first: bool,
    matrix: Option<Matrix>,
    rs: Option<Resampler>,
}

impl Converter {
    fn new(i: AudioFmt, o: AudioFmt) -> Result<Converter> {
        // swr_init: a rematrix whenever the layouts differ; its matrix is built for the
        // output format (integer output normalises)
        let matrix = if i.channels != o.channels { Some(Matrix::new(i.channels, o.channels, fmt::packed(o.format) < fmt::FLT)?) } else { None };
        let mixing = matrix.as_ref().is_some_and(|m| m.mixing());
        let internal = swr_internal(i, o, mixing);
        if internal == fmt::S16P || internal == fmt::S32P {
            ensure!(!mixing && i.rate == o.rate, "unexpected sample conversion");
        }
        // swresample.c: `RSC*out.ch_count/used_ch_count - RSC < out_rate/(float)in_rate - 1.0`
        let resample_first = ((o.channels / i.channels) as f32 - 1.0) < (o.rate as f32 / i.rate as f32 - 1.0);
        let rs = if i.rate != o.rate {
            let ch = if matrix.is_some() && !resample_first { o.channels } else { i.channels };
            Some(Resampler::new(i.rate, o.rate, ch)?)
        } else {
            None
        };
        Ok(Converter { o, internal, resample_first, matrix, rs })
    }

    fn process(&mut self, s: Samples) -> Samples {
        self.run(Some(s))
    }

    fn flush(&mut self) -> Samples {
        self.run(None)
    }

    fn run(&mut self, s: Option<Samples>) -> Samples {
        match self.internal {
            fmt::FLTP => {
                let mut x: Vec<f32> = match s {
                    Some(s) => to_f32(s),
                    None => Vec::new(),
                };
                let flushing = x.is_empty();
                if let Some(m) = &self.matrix
                    && !self.resample_first
                    && !flushing
                {
                    x = m.apply_f32(&x);
                }
                if let Some(rs) = &mut self.rs {
                    x = if flushing { rs.flush() } else { rs.process(&x) };
                }
                if let Some(m) = &self.matrix
                    && self.resample_first
                {
                    x = m.apply_f32(&x);
                }
                from_f32(x, self.o.format)
            }
            fmt::DBLP => {
                let mut x: Vec<f64> = match s {
                    Some(Samples::F64(v)) => v,
                    Some(other) => to_f32(other).into_iter().map(|v| v as f64).collect(),
                    None => Vec::new(),
                };
                let flushing = x.is_empty();
                if let Some(m) = &self.matrix
                    && !self.resample_first
                    && !flushing
                {
                    x = m.apply_f64(&x);
                }
                if let Some(rs) = &mut self.rs {
                    // resampled in float (crate::audio::resample has no double kernel)
                    let f: Vec<f32> = x.iter().map(|&v| v as f32).collect();
                    let r = if flushing { rs.flush() } else { rs.process(&f) };
                    x = r.into_iter().map(|v| v as f64).collect();
                }
                if let Some(m) = &self.matrix
                    && self.resample_first
                {
                    x = m.apply_f64(&x);
                }
                from_f64(x, self.o.format)
            }
            _ => match s {
                // S16P / S32P: same rate, at most a pick of channels, then a plain conversion
                Some(Samples::I16(mut v)) => {
                    if let Some(m) = &self.matrix {
                        v = m.pick(&v);
                    }
                    match fmt::packed(self.o.format) {
                        fmt::S16 => Samples::I16(v),
                        fmt::DBL => Samples::F64(v.into_iter().map(|x| x as f64 * (1.0 / 32768.0)).collect()),
                        _ => Samples::F32(v.into_iter().map(|x| x as f32 * (1.0 / 32768.0)).collect()),
                    }
                }
                Some(Samples::I32(mut v)) => {
                    if let Some(m) = &self.matrix {
                        v = m.pick(&v);
                    }
                    Samples::I32(v)
                }
                Some(other) => other,
                None => Samples::empty_like(self.o.format),
            },
        }
    }
}

/// audioconvert.c's conversions to float.
fn to_f32(s: Samples) -> Vec<f32> {
    match s {
        Samples::F32(v) => v,
        Samples::F64(v) => v.into_iter().map(|x| x as f32).collect(),
        Samples::I16(v) => v.into_iter().map(|x| x as f32 * (1.0 / 32768.0)).collect(),
        Samples::I32(v) => v.into_iter().map(|x| x as f32 * (1.0 / 2_147_483_648.0)).collect(),
    }
}

fn from_f32(v: Vec<f32>, format: i32) -> Samples {
    match fmt::packed(format) {
        fmt::DBL => Samples::F64(v.into_iter().map(|x| x as f64).collect()),
        // av_clip_int16(lrintf(x * (1 << 15)))
        fmt::S16 => Samples::I16(v.into_iter().map(|x| (x * 32768.0).round_ties_even().clamp(-32768.0, 32767.0) as i16).collect()),
        _ => Samples::F32(v),
    }
}

fn from_f64(v: Vec<f64>, format: i32) -> Samples {
    match fmt::packed(format) {
        fmt::DBL => Samples::F64(v),
        fmt::S16 => Samples::I16(v.into_iter().map(|x| (x * 32768.0).round_ties_even().clamp(-32768.0, 32767.0) as i16).collect()),
        _ => Samples::F32(v.into_iter().map(|x| x as f32).collect()),
    }
}

// ---------------------------------------------------------------------------------------
// The sound side: raw inputs, converters, mix, encoder
// ---------------------------------------------------------------------------------------

/// Frames per read (any size gives the same samples).
const READ_FRAMES: usize = 4096;

/// pcmdec.c + pcm.c: whole frames of the raw file, decoded (s24le to s32 `<< 8`).
struct RawInput {
    r: BufReader<File>,
    format: SampleFormat,
    channels: usize,
    eof: bool,
    /// Bytes of a frame not yet whole.
    carry: Vec<u8>,
}

impl RawInput {
    fn open(t: &RawTrack) -> Result<RawInput> {
        let f = File::open(&t.path).with_context(|| format!("{}: No such file or directory", t.path.display()))?;
        Ok(RawInput { r: BufReader::with_capacity(1 << 16, f), format: t.format, channels: t.channels as usize, eof: false, carry: Vec::new() })
    }

    /// The next block, None at the end.
    fn read(&mut self) -> Result<Option<Samples>> {
        if self.eof {
            return Ok(None);
        }
        let block = self.format.bytes() * self.channels;
        let mut buf = std::mem::take(&mut self.carry);
        let want = READ_FRAMES * block;
        let start = buf.len();
        buf.resize(want, 0);
        let mut got = start;
        while got < want {
            let n = self.r.read(&mut buf[got..])?;
            if n == 0 {
                self.eof = true;
                break;
            }
            got += n;
        }
        buf.truncate(got);
        let whole = got / block * block;
        if !self.eof {
            self.carry = buf[whole..].to_vec();
        }
        buf.truncate(whole);
        if buf.is_empty() {
            return Ok(if self.eof { None } else { Some(Samples::empty_like(self.format.decoded())) });
        }
        Ok(Some(match self.format {
            SampleFormat::F32 => Samples::F32(buf.as_chunks::<4>().0.iter().map(|b| f32::from_le_bytes(*b)).collect()),
            SampleFormat::F64 => Samples::F64(buf.as_chunks::<8>().0.iter().map(|b| f64::from_le_bytes(*b)).collect()),
            SampleFormat::S16 => Samples::I16(buf.as_chunks::<2>().0.iter().map(|b| i16::from_le_bytes(*b)).collect()),
            SampleFormat::S24 => Samples::I32(buf.as_chunks::<3>().0.iter().map(|b| i32::from_le_bytes([0, b[0], b[1], b[2]])).collect()),
            SampleFormat::S32 => Samples::I32(buf.as_chunks::<4>().0.iter().map(|b| i32::from_le_bytes(*b)).collect()),
        }))
    }
}

/// One input through its converters into the mix.
struct Branch {
    input: RawInput,
    convs: Vec<Converter>,
    /// Converted samples not yet mixed.
    fifo: Samples,
    pos: usize,
    done: bool,
}

impl Branch {
    fn avail(&self) -> usize {
        self.fifo.len() - self.pos
    }

    /// Reads and converts one more block; at the end, flushes the converters.
    fn pull(&mut self) -> Result<()> {
        if self.done {
            return Ok(());
        }
        match self.input.read()? {
            Some(mut s) => {
                for c in &mut self.convs {
                    s = c.process(s);
                }
                self.fifo.append(s);
            }
            None => {
                // EOF through the chain: each converter's tail goes through the next ones
                for k in 0..self.convs.len() {
                    let mut s = self.convs[k].flush();
                    for c in &mut self.convs[k + 1..] {
                        s = c.process(s);
                    }
                    self.fifo.append(s);
                }
                self.done = true;
            }
        }
        Ok(())
    }

    fn compact(&mut self) {
        if self.pos > (1 << 16) {
            match &mut self.fifo {
                Samples::F32(v) => drop(v.drain(..self.pos)),
                Samples::F64(v) => drop(v.drain(..self.pos)),
                Samples::I16(v) => drop(v.drain(..self.pos)),
                Samples::I32(v) => drop(v.drain(..self.pos)),
            }
            self.pos = 0;
        }
    }
}

/// An encoded sound packet in the encoder's time base (1/sample rate).
#[derive(Debug, Clone)]
struct SoundPkt {
    pts: i64,
    duration: i64,
    data: Vec<u8>,
    /// `AV_PKT_DATA_SKIP_SAMPLES` present: its discard padding (end samples).
    skip_side: Option<u32>,
}

enum Encoder {
    Aac { enc: Box<AacEncoder>, packets: u64 },
    #[cfg(feature = "worker")]
    Opus(Box<captare_codecs::opus::Encoder>),
}

impl Encoder {
    fn new(sound: Sound, f: AudioFmt) -> Result<Encoder> {
        match sound {
            Sound::Aac160k => Ok(Encoder::Aac { enc: Box::new(AacEncoder::new(f.rate, f.channels as u16, 160_000)?), packets: 0 }),
            #[cfg(feature = "worker")]
            Sound::Opus128k => Ok(Encoder::Opus(Box::new(captare_codecs::opus::Encoder::new(f.rate, f.channels as u32, 128_000)?))),
            #[cfg(not(feature = "worker"))]
            Sound::Opus128k => bail!("Opus needs the captare-media program (the worker feature)"),
        }
    }

    fn extradata(&self) -> Vec<u8> {
        match self {
            Encoder::Aac { enc, .. } => enc.extradata().to_vec(),
            #[cfg(feature = "worker")]
            Encoder::Opus(e) => e.head(),
        }
    }

    fn initial_padding(&self) -> i64 {
        match self {
            Encoder::Aac { enc, .. } => enc.initial_padding() as i64,
            #[cfg(feature = "worker")]
            Encoder::Opus(e) => e.initial_padding() as i64,
        }
    }

    fn frame_size(&self) -> u32 {
        match self {
            Encoder::Aac { .. } => crate::audio::aac::FRAME_SIZE as u32,
            #[cfg(feature = "worker")]
            Encoder::Opus(e) => e.frame_size() as u32,
        }
    }

    fn bit_rate(&self) -> u64 {
        match self {
            Encoder::Aac { enc, .. } => enc.bit_rate().max(0) as u64,
            #[cfg(feature = "worker")]
            Encoder::Opus(_) => 128_000,
        }
    }

    fn encode(&mut self, s: Samples, out: &mut VecDeque<SoundPkt>) -> Result<()> {
        if s.len() == 0 {
            return Ok(());
        }
        match self {
            Encoder::Aac { enc, packets } => {
                let v = to_f32(s);
                for p in enc.encode(&v)? {
                    out.push_back(aac_pkt(p, packets));
                }
            }
            #[cfg(feature = "worker")]
            Encoder::Opus(e) => {
                // libopus takes s16 through opus_encode() in FFmpeg; the wrapper here is float
                // only (the same values, see the notes)
                let mut v = to_f32(s);
                let order = opus_input_order(e.channels() as usize);
                if order.iter().enumerate().any(|(k, &c)| k != c) {
                    v = v.chunks_exact(order.len()).flat_map(|f| order.iter().map(move |&c| f[c])).collect();
                }
                for p in e.encode(&v)? {
                    out.push_back(opus_pkt(p));
                }
            }
        }
        Ok(())
    }

    fn flush(&mut self, out: &mut VecDeque<SoundPkt>) -> Result<()> {
        match self {
            Encoder::Aac { enc, packets } => {
                for p in enc.flush()? {
                    out.push_back(aac_pkt(p, packets));
                }
            }
            #[cfg(feature = "worker")]
            Encoder::Opus(e) => {
                for p in e.flush()? {
                    out.push_back(opus_pkt(p));
                }
            }
        }
        Ok(())
    }
}

/// audio_frame_queue.c's side data for the AAC encoder's packets: on the first (the encoder
/// delay) and on any packet with fewer than 1024 samples (discard padding).
fn aac_pkt(p: Packet, packets: &mut u64) -> SoundPkt {
    let frame = crate::audio::aac::FRAME_SIZE as i64;
    let discard = (frame - p.duration).max(0) as u32;
    let skip_side = (*packets == 0 || discard > 0).then_some(discard);
    *packets += 1;
    SoundPkt { pts: p.pts, duration: p.duration, data: p.data, skip_side }
}

/// libopusenc.c's tables for mapping family -1 (captare-codecs uses the same ones):
/// `libavcodec_libopus_channel_map` (input channel -> coded channel) and
/// `opus_vorbis_channel_map` (Vorbis-order output slot -> coded channel, in the header).
#[cfg_attr(not(feature = "worker"), allow(dead_code))]
const LIBOPUS_MAP: [&[usize]; 8] = [&[0], &[0, 1], &[0, 1, 2], &[0, 1, 2, 3], &[0, 1, 3, 4, 2], &[0, 1, 4, 5, 2, 3], &[0, 1, 5, 6, 2, 4, 3], &[0, 1, 6, 7, 4, 5, 2, 3]];
#[cfg_attr(not(feature = "worker"), allow(dead_code))]
const VORBIS_MAP: [&[usize]; 8] = [&[0], &[0, 1], &[0, 2, 1], &[0, 1, 2, 3], &[0, 4, 1, 2, 3], &[0, 4, 1, 2, 3, 5], &[0, 4, 1, 2, 3, 5, 6], &[0, 6, 1, 2, 3, 4, 5, 7]];
/// Where each of FFmpeg's default-layout channels belongs in Vorbis order (the decoder's
/// output order for family 1): 5.0 FL FC FR BL BR, 5.1 FL FC FR BL BR LFE, 6.1 FL FC FR SL SR
/// BC LFE, 7.1 FL FC FR SL SR BL BR LFE.
#[cfg_attr(not(feature = "worker"), allow(dead_code))]
const VORBIS_SLOT: [&[usize]; 8] = [&[0], &[0, 1], &[0, 2, 1], &[0, 1, 2, 3], &[0, 2, 1, 3, 4], &[0, 2, 1, 5, 3, 4], &[0, 2, 1, 6, 5, 3, 4], &[0, 2, 1, 7, 5, 6, 3, 4]];

/// The channel order to hand the encoder so that every channel decodes on its own speaker.
/// FFmpeg's tables do that for 5.1 and 7.1 (the order stays as it is) but not for 5.0 and 6.1,
/// whose channels FFmpeg's own files put on other speakers: a deliberate fix here. Input slot
/// k of the encoder gets FFmpeg channel `order[k]`.
#[cfg_attr(not(feature = "worker"), allow(dead_code))]
pub(crate) fn opus_input_order(channels: usize) -> Vec<usize> {
    let Some(i) = channels.checked_sub(1).filter(|&i| i < 8) else { return (0..channels).collect() };
    if channels == 3 || channels == 4 {
        // refused (FFmpeg's layouts are not the Vorbis ones); never encoded
        return (0..channels).collect();
    }
    let mut order = vec![0; channels];
    for c in 0..channels {
        let coded = VORBIS_MAP[i][VORBIS_SLOT[i][c]];
        let k = LIBOPUS_MAP[i].iter().position(|&x| x == coded).unwrap_or(c);
        order[k] = c;
    }
    order
}

#[cfg(feature = "worker")]
fn opus_pkt(p: captare_codecs::opus::Packet) -> SoundPkt {
    let skip_side = (p.skip_start > 0 || p.discard_padding > 0).then_some(p.discard_padding);
    SoundPkt { pts: p.pts, duration: p.duration as i64, data: p.data, skip_side }
}

/// The filter graph and the encoder, pulled one block at a time.
struct SoundSide {
    branches: Vec<Branch>,
    /// The mix format (None: one input passed on).
    mix: Option<AudioFmt>,
    post: Vec<Converter>,
    enc: Encoder,
    out: VecDeque<SoundPkt>,
    finished: bool,
}

impl SoundSide {
    fn new(tracks: &[RawTrack], plan: &Plan, sound: Sound) -> Result<SoundSide> {
        let mut branches = Vec::new();
        for (t, chain) in tracks.iter().zip(&plan.inputs) {
            let convs = chain.iter().map(|&(i, o)| Converter::new(i, o)).collect::<Result<Vec<_>>>()?;
            let last = chain.last().map(|c| c.1.format).unwrap_or(t.format.decoded());
            branches.push(Branch { input: RawInput::open(t)?, convs, fifo: Samples::empty_like(last), pos: 0, done: false });
        }
        let post = plan.post.iter().map(|&(i, o)| Converter::new(i, o)).collect::<Result<Vec<_>>>()?;
        let enc = Encoder::new(sound, plan.encoder)?;
        Ok(SoundSide { branches, mix: plan.mix, post, enc, out: VecDeque::new(), finished: false })
    }

    /// Makes at least one more packet available unless the sound has ended; false at the
    /// end.
    fn produce(&mut self) -> Result<bool> {
        while self.out.is_empty() && !self.finished {
            self.step()?;
        }
        Ok(!self.out.is_empty())
    }

    fn step(&mut self) -> Result<()> {
        for b in &mut self.branches {
            if !b.done && b.avail() < READ_FRAMES * 4 {
                b.pull()?;
            }
        }
        let all_done = self.branches.iter().all(|b| b.done);
        let mixed = match self.mix {
            None => {
                let b = &mut self.branches[0];
                let n = b.avail();
                let s = take(&b.fifo, b.pos, n);
                b.pos += n;
                b.compact();
                s
            }
            Some(m) => {
                let ch = m.channels;
                // amix: inputs still running hold the mix back; ended ones add nothing more
                let frames = if all_done {
                    self.branches.iter().map(|b| b.avail() / ch).max().unwrap_or(0)
                } else {
                    self.branches.iter().filter(|b| !b.done).map(|b| b.avail() / ch).min().unwrap_or(0)
                };
                let s = mix(&mut self.branches, frames * ch, m.format);
                for b in &mut self.branches {
                    b.compact();
                }
                s
            }
        };
        let mut s = mixed;
        for c in &mut self.post {
            s = c.process(s);
        }
        self.enc.encode(s, &mut self.out)?;
        if all_done && self.branches.iter().all(|b| b.avail() == 0) {
            for k in 0..self.post.len() {
                let mut s = self.post[k].flush();
                for c in &mut self.post[k + 1..] {
                    s = c.process(s);
                }
                self.enc.encode(s, &mut self.out)?;
            }
            self.enc.flush(&mut self.out)?;
            self.finished = true;
        }
        Ok(())
    }
}

fn take(s: &Samples, pos: usize, n: usize) -> Samples {
    match s {
        Samples::F32(v) => Samples::F32(v[pos..pos + n].to_vec()),
        Samples::F64(v) => Samples::F64(v[pos..pos + n].to_vec()),
        Samples::I16(v) => Samples::I16(v[pos..pos + n].to_vec()),
        Samples::I32(v) => Samples::I32(v[pos..pos + n].to_vec()),
    }
}

/// af_amix.c with normalize=0: each output sample is `+0.0`, plus each running input's
/// sample in input order (`vector_fmac_scalar` with scale 1), in float or double.
fn mix(branches: &mut [Branch], n: usize, format: i32) -> Samples {
    if fmt::packed(format) == fmt::DBL {
        let mut out = vec![0f64; n];
        for b in branches.iter_mut() {
            let k = b.avail().min(n);
            if let Samples::F64(v) = &b.fifo {
                for (o, x) in out.iter_mut().zip(&v[b.pos..b.pos + k]) {
                    *o += *x;
                }
            }
            b.pos += k;
        }
        Samples::F64(out)
    } else {
        let mut out = vec![0f32; n];
        for b in branches.iter_mut() {
            let k = b.avail().min(n);
            if let Samples::F32(v) = &b.fifo {
                for (o, x) in out.iter_mut().zip(&v[b.pos..b.pos + k]) {
                    *o += *x;
                }
            }
            b.pos += k;
        }
        Samples::F32(out)
    }
}

// ---------------------------------------------------------------------------------------
// -shortest: the muxer's sync queue (fftools/sync_queue.c, packets, every stream limiting)
// ---------------------------------------------------------------------------------------

enum Item {
    Video(Pkt),
    Sound(SoundPkt),
}

struct SqStream {
    fifo: VecDeque<(Option<i64>, Item)>,
    tb: Rational,
    head_ts: Option<i64>,
    finished: bool,
}

struct SyncQueue {
    streams: Vec<SqStream>,
    head_stream: Option<usize>,
    head_finished_stream: Option<usize>,
    finished: bool,
}

/// `av_compare_ts`.
fn compare_ts(a: i64, tb_a: Rational, b: i64, tb_b: Rational) -> std::cmp::Ordering {
    let x = a as i128 * tb_a.num as i128 * tb_b.den as i128;
    let y = b as i128 * tb_b.num as i128 * tb_a.den as i128;
    x.cmp(&y)
}

impl SyncQueue {
    fn new(tbs: &[Rational]) -> SyncQueue {
        SyncQueue {
            streams: tbs.iter().map(|&tb| SqStream { fifo: VecDeque::new(), tb, head_ts: None, finished: false }).collect(),
            head_stream: None,
            head_finished_stream: None,
            finished: false,
        }
    }

    fn finish_stream(&mut self, i: usize) {
        self.streams[i].finished = true;
        if let Some(h) = self.streams[i].head_ts {
            let new_head = match self.head_finished_stream {
                None => true,
                Some(f) => {
                    let s = &self.streams[f];
                    compare_ts(h, self.streams[i].tb, s.head_ts.unwrap_or(i64::MIN), s.tb).is_lt()
                }
            };
            if new_head {
                self.head_finished_stream = Some(i);
            }
            let f = self.head_finished_stream.unwrap_or(i);
            let (fh, ftb) = (self.streams[f].head_ts.unwrap_or(i64::MIN), self.streams[f].tb);
            for k in 0..self.streams.len() {
                if k == f {
                    continue;
                }
                let s = &mut self.streams[k];
                if let Some(h1) = s.head_ts
                    && compare_ts(fh, ftb, h1, s.tb).is_le()
                {
                    s.finished = true;
                }
            }
        }
        if self.streams.iter().all(|s| s.finished) {
            self.finished = true;
        }
    }

    fn queue_head_update(&mut self) {
        if self.head_stream.is_none() {
            if self.streams.iter().any(|s| s.head_ts.is_none()) {
                return;
            }
            self.head_stream = Some(0);
        }
        for i in 0..self.streams.len() {
            let h = self.head_stream.unwrap_or(0);
            let (o, hd) = (&self.streams[i], &self.streams[h]);
            if let (Some(a), Some(b)) = (o.head_ts, hd.head_ts)
                && compare_ts(a, o.tb, b, hd.tb).is_lt()
            {
                self.head_stream = Some(i);
            }
        }
    }

    fn update_ts(&mut self, i: usize, ts: i64) {
        if self.streams[i].head_ts.is_some_and(|h| h >= ts) {
            return;
        }
        self.streams[i].head_ts = Some(ts);
        if let Some(f) = self.head_finished_stream {
            let s = &self.streams[f];
            if compare_ts(s.head_ts.unwrap_or(i64::MIN), s.tb, ts, self.streams[i].tb).is_le() {
                self.finish_stream(i);
            }
        }
        if self.head_stream.is_none() || self.head_stream == Some(i) {
            self.queue_head_update();
        }
    }

    /// `sq_send`; false when the stream takes no more packets (EOF).
    fn send(&mut self, i: usize, end: Option<i64>, item: Item) -> bool {
        if self.streams[i].finished {
            return false;
        }
        self.streams[i].fifo.push_back((end, item));
        if let Some(ts) = end {
            self.update_ts(i, ts);
        }
        true
    }

    /// `sq_send(NULL)`.
    fn eof(&mut self, i: usize) {
        self.finish_stream(i);
    }

    /// `sq_receive(-1)`: the next packet that may go to the muxer.
    fn receive(&mut self) -> Option<(usize, Item)> {
        for i in 0..self.streams.len() {
            let st = &self.streams[i];
            let Some((end, _)) = st.fifo.front() else { continue };
            let release = match (end, self.head_stream) {
                (None, _) => true,
                (Some(ts), Some(h)) => {
                    let hd = &self.streams[h];
                    compare_ts(*ts, st.tb, hd.head_ts.unwrap_or(i64::MIN), hd.tb).is_le()
                }
                (Some(_), None) => false,
            };
            if release {
                return self.streams[i].fifo.pop_front().map(|(_, it)| (i, it));
            }
        }
        None
    }
}

// ---------------------------------------------------------------------------------------
// The run
// ---------------------------------------------------------------------------------------

/// Per input stream on the copy side (fftools `DemuxStream`).
#[derive(Debug, Clone, Default)]
struct DemuxState {
    saw_first_ts: bool,
    dts: i64,
    next_dts: Option<i64>,
}

enum Output {
    Mp4(Box<Mp4Writer<File>>),
    Mkv { w: Box<MkvWriter<BufWriter<File>>>, il: Interleaver, neg: NegTs },
}

impl Output {
    fn write(&mut self, p: OutPkt, skip_side: Option<u32>) -> Result<()> {
        match self {
            Output::Mp4(w) => {
                let extra = if skip_side.is_some() { PacketExtra { discard_padding: skip_side, ..p.mp4x } } else { p.mp4x };
                w.write_packet_ext(Packet { track: p.stream, pts: p.pts, dts: p.dts, duration: p.duration, keyframe: p.key, data: p.data }, extra)
            }
            Output::Mkv { w, il, neg } => {
                il.push(p);
                while let Some(p) = il.pop(false) {
                    write_mkv(w, neg, il, p)?;
                }
                Ok(())
            }
        }
    }

    fn finish(self) -> Result<()> {
        match self {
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
        Ok(())
    }
}

/// `mux_fixup_ts` for the encoded sound: rescaled, then the dts checks.
struct SoundMux {
    in_tb: Rational,
    out_tb: Rational,
    strict: i64,
    last_mux_dts: Option<i64>,
}

impl SoundMux {
    fn fixup(&mut self, k: usize, p: SoundPkt) -> (OutPkt, Option<u32>) {
        let mut pts = rescale_q(p.pts, self.in_tb, self.out_tb);
        let mut dts = pts;
        let duration = rescale_q(p.duration, self.in_tb, self.out_tb);
        if let Some(last) = self.last_mux_dts {
            let max = last + self.strict;
            if dts < max {
                log::debug!("Non-monotonic DTS; previous: {last}, current: {dts}; changing to {max}");
                if pts >= dts {
                    pts = pts.max(max);
                }
                dts = max;
            }
        }
        self.last_mux_dts = Some(dts);
        let discard = p.skip_side.unwrap_or(0) as i64;
        (OutPkt { stream: k, pts, dts, duration, key: true, data: p.data, mp4x: PacketExtra::default(), mkv_discard: discard }, p.skip_side)
    }
}

#[allow(clippy::too_many_arguments)]
fn run(video: &Path, tracks: &[RawTrack], output: &Path, kind: OutKind, sound: Sound, faststart: bool, cancel: &AtomicBool, o: &MuxOptions, created: &mut bool) -> Result<()> {
    // the inputs open first, as in ffmpeg (a missing file fails before any output)
    let mut input = Input::open(video).with_context(|| format!("opening {}", video.display()))?;
    for t in tracks {
        File::open(&t.path).with_context(|| format!("{}: No such file or directory", t.path.display()))?;
    }
    let streams: Vec<StreamInfo> = input.streams.clone();
    // -map 0:v
    let mapped: Vec<usize> = (0..streams.len()).filter(|&i| streams[i].track.is_video()).collect();
    ensure!(!mapped.is_empty(), "Stream map '0:v' matches no streams.");
    let nv = mapped.len();
    let mut out_index = vec![None; streams.len()];
    for (k, &i) in mapped.iter().enumerate() {
        out_index[i] = Some(k);
    }

    let fmts: Vec<(i32, u32, usize)> = tracks.iter().map(|t| (t.format.decoded(), t.rate, t.channels as usize)).collect();
    let plan = negotiate(&fmts, sound)?;
    // libopusenc.c (mapping family -1): the layout must be the Vorbis one for its count; FFmpeg's
    // default 2.1 and 4.0 are not (3.0 and quad are), so FFmpeg refuses those
    if sound == Sound::Opus128k && matches!(plan.encoder.channels, 3 | 4) {
        bail!("Invalid channel layout {} for specified mapping family -1.", layout_name(plan.encoder.channels));
    }
    log::debug!("sound plan: {plan:?}");
    let mut snd = SoundSide::new(tracks, &plan, sound)?;
    let enc_rate = plan.encoder.rate as i64;
    let codec = match sound {
        Sound::Aac160k => Codec::Aac,
        Sound::Opus128k => Codec::Opus,
    };

    // output streams: the copied video, then the sound
    let mut copies = Vec::new();
    let mut out_tracks = Vec::new();
    for &i in &mapped {
        let s = &streams[i];
        let in_tb = reduce(s.tb());
        let out_tb = match kind {
            OutKind::Mp4(_) => {
                let mut ts = in_tb.den;
                while ts < 10000 {
                    ts *= 2;
                }
                Rational::new(1, ts)
            }
            OutKind::Mkv | OutKind::Webm => MS,
        };
        copies.push(CopyStream {
            started: false,
            in_tb: s.tb(),
            out_tb,
            is_audio: false,
            is_av: true,
            sample_rate: 0,
            frame_size: 0,
            codec: s.track.codec,
            channels: 0,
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
    let sound_tb = match kind {
        OutKind::Mp4(_) => Rational::new(1, enc_rate),
        OutKind::Mkv | OutKind::Webm => MS,
    };
    out_tracks.push(Track {
        codec,
        kind: TrackKind::Audio { sample_rate: plan.encoder.rate, channels: plan.encoder.channels as u16 },
        time_base: sound_tb,
        extradata: snd.enc.extradata(),
        duration: None,
        codec_tag: String::new(),
    });
    // The pictures are read (they say how long the sound is) and not written.
    let written = if o.sound_only { nv } else { 0 };
    out_tracks.drain(..written);
    let mut smux = SoundMux { in_tb: Rational::new(1, enc_rate), out_tb: sound_tb, strict: if matches!(kind, OutKind::Mp4(_)) { 1 } else { 0 }, last_mux_dts: None };
    let enc_name = match sound {
        Sound::Aac160k => "aac",
        Sound::Opus128k => "libopus",
    };

    *created = true;
    let mut out = match kind {
        OutKind::Mp4(flavor) => {
            let mut tracks_opts: Vec<Mp4TrackOptions> = mapped[written..].iter().map(|&i| input.mp4_mux.get(i).cloned().unwrap_or_default()).collect();
            tracks_opts.push(Mp4TrackOptions { bit_rate: snd.enc.bit_rate(), ..Mp4TrackOptions::default() });
            let mut opts = Mp4Options {
                faststart,
                encoding_tool: if o.bitexact { None } else { Mp4Options::default().encoding_tool },
                creation_time: input.creation_time,
                tracks: tracks_opts,
                ..Mp4Options::default()
            };
            if let Some(h) = mapped.iter().map(|&i| &streams[i].track).find(|t| t.codec == Codec::Hevc) {
                opts.hevc_tag = if h.codec_tag == "hvc1" { *b"hvc1" } else { *b"hev1" };
            }
            let mut w = Mp4Writer::create_flavored(output, &out_tracks, opts, flavor)?;
            for (k, &i) in mapped[written..].iter().enumerate() {
                if let Some(m) = streams[i].matrix {
                    w.set_display_matrix(k, m);
                }
            }
            Output::Mp4(Box::new(w))
        }
        OutKind::Mkv | OutKind::Webm => {
            let webm = kind == OutKind::Webm;
            let mut opts = match input.mkv_opts.clone() {
                Some((mut m, _)) => {
                    m.webm = webm;
                    m.tracks = mapped.iter().map(|&i| m.tracks.get(i).cloned().unwrap_or_default()).collect();
                    m
                }
                None => MkvOptions { webm, tracks: vec![MkvTrackOptions::default(); nv], ..MkvOptions::default() },
            };
            if webm {
                opts.write_crc = false;
            }
            let app = if o.bitexact { "Lavf".to_string() } else { MkvOptions::default().app };
            if o.bitexact {
                opts.bitexact = true;
                set_encoder(&mut opts.metadata, None);
            } else {
                set_encoder(&mut opts.metadata, Some(&app));
            }
            opts.app = app.clone();
            // the encoder's codec parameters: initial_padding, frame_size, the sample format's
            // width (bits_per_raw_sample stays 0 behind the filters)
            let bits = if fmt::bytes(plan.encoder.format) == 2 { 16 } else { 32 };
            let enc_tag = if o.bitexact { format!("Lavc {enc_name}") } else { format!("{app} {enc_name}") };
            opts.tracks.push(MkvTrackOptions {
                initial_padding: Some(snd.enc.initial_padding()),
                frame_size: Some(snd.enc.frame_size()),
                bit_depth: Some(bits),
                metadata: vec![("encoder".into(), enc_tag)],
                ..MkvTrackOptions::default()
            });
            let pad = snd.enc.initial_padding();
            let mut lowest = vec![0i64; nv];
            lowest.push(if pad != 0 { -rescale_q(pad, Rational::new(1, enc_rate), MS) } else { 0 });
            let file = File::create(output).with_context(|| format!("creating {}", output.display()))?;
            let w = MkvWriter::with_options(BufWriter::new(file), &out_tracks, opts)?;
            let codecs: Vec<Codec> = out_tracks.iter().map(|t| t.codec).collect();
            let neg = NegTs { make_zero: false, use_pts: true, lowest, offsets: None };
            Output::Mkv { w: Box::new(w), il: Interleaver::new(codecs), neg }
        }
    };

    // the sync queue: the video streams in their input time bases, the sound in 1/rate
    let mut tbs: Vec<Rational> = mapped.iter().map(|&i| streams[i].tb()).collect();
    tbs.push(Rational::new(1, enc_rate));
    let mut sq = SyncQueue::new(&tbs);
    let ts_offset = -input.start_us.unwrap_or(0);
    let mut ds: Vec<DemuxState> = vec![DemuxState::default(); streams.len()];
    let mut video_done = false;
    let mut sound_done = false;
    // how far each side has got, as the largest packet end sent (for alternating the reads)
    let mut video_pos: Option<(i64, Rational)> = None;
    let mut sound_pos: Option<(i64, Rational)> = None;

    loop {
        if cancel.load(Ordering::Relaxed) {
            bail!("cancelled");
        }
        if video_done && sound_done {
            break;
        }
        let video_turn = if video_done {
            false
        } else if sound_done {
            true
        } else {
            match (video_pos, sound_pos) {
                (None, _) => true,
                (_, None) => false,
                (Some((a, ta)), Some((b, tb))) => compare_ts(a, ta, b, tb).is_le(),
            }
        };
        if video_turn {
            let p = match input.read() {
                Ok(Some(p)) => Some(p),
                Ok(None) => None,
                Err(e) => {
                    log::warn!("Error during demuxing: {e:#}");
                    None
                }
            };
            let Some(p) = p else {
                for k in 0..nv {
                    sq.eof(k);
                }
                video_done = true;
                drain(&mut sq, &mut out, &mut copies, &mut smux, nv, written)?;
                continue;
            };
            let Some(&Some(k)) = out_index.get(p.stream) else { continue };
            if let Some(p) = streamcopy(&streams[p.stream], &mut ds[p.stream], &mut copies[k], ts_offset, p) {
                let end = p.pts.map(|t| t + p.duration);
                if let Some(e) = end {
                    let tb = streams[mapped[k]].tb();
                    if video_pos.is_none_or(|(a, ta)| compare_ts(e, tb, a, ta).is_gt()) {
                        video_pos = Some((e, tb));
                    }
                }
                sq.send(k, end, Item::Video(p));
            }
            if (0..nv).all(|k| sq.streams[k].finished) {
                video_done = true;
            }
        } else {
            if snd.produce()? {
                let p = snd.out.pop_front().expect("a sound packet");
                let end = p.pts + p.duration;
                sound_pos = Some((end, Rational::new(1, enc_rate)));
                if !sq.send(nv, Some(end), Item::Sound(p)) {
                    sound_done = true;
                }
            } else {
                sq.eof(nv);
                sound_done = true;
            }
            if sq.streams[nv].finished {
                sound_done = true;
            }
        }
        drain(&mut sq, &mut out, &mut copies, &mut smux, nv, written)?;
    }
    for k in 0..=nv {
        if !sq.streams[k].finished {
            sq.eof(k);
        }
    }
    drain(&mut sq, &mut out, &mut copies, &mut smux, nv, written)?;
    out.finish()
}

/// Every packet the sync queue releases, through `mux_fixup_ts` to the muxer.
fn drain(sq: &mut SyncQueue, out: &mut Output, copies: &mut [CopyStream], smux: &mut SoundMux, nv: usize, skipped: usize) -> Result<()> {
    while let Some((k, item)) = sq.receive() {
        match item {
            Item::Video(_) if skipped > 0 => {}
            Item::Video(p) => {
                let op = mux_fixup(&mut copies[k], k, p)?;
                out.write(op, None)?;
            }
            Item::Sound(p) => {
                let (op, side) = smux.fixup(nv - skipped, p);
                out.write(op, side)?;
            }
        }
    }
    Ok(())
}

/// The input side of a copied packet (fftools `ts_fixup`, `ts_discontinuity_detect`,
/// `ist_dts_update`) and `of_streamcopy`, as crate::remux runs them without -ss / -to.
fn streamcopy(s: &StreamInfo, d: &mut DemuxState, c: &mut CopyStream, ts_offset: i64, mut p: Pkt) -> Option<Pkt> {
    let off = rescale_q(ts_offset, US, s.tb());
    p.dts = p.dts.map(|t| t + off);
    p.pts = p.pts.map(|t| t + off);
    if let (Some(next), Some(dts)) = (d.next_dts, p.dts) {
        if (rescale_q(dts, s.tb(), US) - next).abs() > DTS_ERROR_THRESHOLD * AV_TIME_BASE {
            log::warn!("DTS {dts}, next:{next} st:{} invalid dropping", p.stream);
            p.dts = None;
        }
        if let Some(pts) = p.pts
            && (rescale_q(pts, s.tb(), US) - next).abs() > DTS_ERROR_THRESHOLD * AV_TIME_BASE
        {
            log::warn!("PTS {pts}, next:{next} invalid dropping st:{}", p.stream);
            p.pts = None;
        }
    }
    if !d.saw_first_ts {
        d.dts = match s.avg_frame_rate.filter(|r| r.num != 0 && r.den != 0) {
            Some(r) => (-((s.video_delay as i64) * AV_TIME_BASE) as f64 / r.as_f64()) as i64,
            None => 0,
        };
        if let Some(pts) = p.pts {
            d.dts += rescale_q(pts, s.tb(), US);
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
    if p.duration != 0 {
        next += rescale_q(p.duration, s.tb(), US);
    }
    d.next_dts = Some(next);
    if !c.started && !p.key {
        return None;
    }
    if p.dts.is_none() {
        p.dts = Some(rescale_q(dts_est, US, c.in_tb));
    }
    c.started = true;
    Some(p)
}

fn same_file(a: &Path, b: &Path) -> bool {
    match (a.canonicalize(), b.canonicalize()) {
        (Ok(x), Ok(y)) => x == y,
        _ => a == b,
    }
}

#[cfg(test)]
#[path = "soundmux_tests.rs"]
mod tests;
