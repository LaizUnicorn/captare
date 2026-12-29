//! H.264 pictures of MPEG transport and program streams (.ts, .mpg, .vob), of AVI and of FLV: the file
//! is read here and only decoded by Windows, whose own readers of such streams lose the last
//! picture (Windows Server 2025), refuse short files without sound, and land anywhere after a
//! seek, whose reader of AVI gives the pictures the times they are stored at, not shown at, and
//! which has none of FLV.
//!
//! Many streams say the time of some pictures only (.mpg: one in three). The others' are worked
//! out here: which ones Windows makes up depends on its version.

use std::collections::VecDeque;
use std::mem::ManuallyDrop;
use std::path::Path;

use anyhow::{Context, Result, anyhow, bail};
use windows::Win32::Media::MediaFoundation::*;

use super::mf::{MFCreateMediaType, MFCreateMemoryBuffer, MFCreateSample, startup, transforms};
use crate::decode::VideoInfo;
use crate::demux::cut::Cutter;
use crate::demux::es::{Format, Frames};
use crate::fields::{Pairs, Piece, sets_at_start};

/// Added to the times given to Windows, which are never to be negative (100 ns).
const EARLY: i64 = 600_000_000;

/// The most pictures that wait for one with a time. Those before it are the ones that began
/// before the key frame, and H.264 moves no picture further than this.
const UNTIMED: usize = 16;

/// Pictures decoded and not given yet.
struct Waiting {
    /// NV12, its time (NaN until a later one tells) and format.
    list: VecDeque<(Vec<u8>, f64, VideoInfo)>,
    /// The time of the last one, once one is known, and that of the piece decoding began with.
    last: Option<f64>,
    from: f64,
}

impl Waiting {
    fn new() -> Waiting {
        Waiting { list: VecDeque::new(), last: None, from: 0.0 }
    }

    /// `told`: the time the decoder says it has.
    fn push(&mut self, data: Vec<u8>, told: Option<f64>, info: VideoInfo) {
        let frame = info.frame();
        let time = told.or(self.last.map(|l| l + frame));
        if let (None, Some(t)) = (self.last, time) {
            self.list.iter_mut().rev().zip(1..).for_each(|(p, n)| p.1 = t - n as f64 * frame);
        }
        self.last = time;
        self.list.push_back((data, time.unwrap_or(f64::NAN), info));
        if self.list.len() > UNTIMED {
            self.settle();
        }
    }

    /// Nothing will tell the times any more: counted from where decoding began.
    fn settle(&mut self) {
        if self.last.is_some() {
            return;
        }
        for p in &mut self.list {
            p.1 = self.from;
            self.last = Some(self.from);
            self.from += p.2.frame();
        }
    }

    /// Whether the next one can be given.
    fn ready(&self) -> bool {
        self.list.front().is_some_and(|p| !p.1.is_nan())
    }
}

/// The times of an AVI's pictures: those they are stored at, in the order they are shown in.
struct Stored {
    /// Of those given to the decoder and not come out yet.
    times: VecDeque<f64>,
    /// What tells the fields of a picture that are stored one by one.
    pairs: Pairs,
    /// The parameter sets at the start of the file, for the first picture after a seek.
    sets: Option<Vec<u8>>,
    lead: bool,
    /// Decoding began at a key frame of an open group: where those stored after it and shown before
    /// it stand, which can't be decoded; whether there may be more, and whether none came out yet.
    before: Vec<f64>,
    more: bool,
    first: bool,
}

impl Stored {
    fn given(&mut self, data: &[u8], time: f64) {
        if self.pairs.piece(data) == Piece::Second {
            // (FFmpeg gives the picture the place of its last piece then.)
            self.times.pop_back();
        }
        // (The first that isn't a B-picture is shown after the key frame.)
        self.more &= self.first && (self.times.is_empty() || b_picture(data));
        if self.more && !self.times.is_empty() {
            self.before.push(time);
        }
        self.times.push_back(time);
    }

    /// Decoding begins somewhere else.
    fn clear(&mut self) {
        self.times.clear();
        self.pairs.clear();
        self.before.clear();
        (self.more, self.first) = (true, true);
    }

    /// The time of the next picture, which is stored at `told`.
    fn shown(&mut self, told: Option<f64>, frame: f64) -> Option<f64> {
        if std::mem::take(&mut self.first) {
            // Theirs come first.
            self.times.drain(..self.before.len().min(self.times.len().saturating_sub(1)));
        }
        // Those the decoder gave no picture for, being damaged: H.264 moves none so far.
        while self.times.front().zip(told).is_some_and(|(t, told)| t + (2 * UNTIMED + 1) as f64 * frame < told) {
            self.times.pop_front();
        }
        self.times.pop_front()
    }
}

/// Whether a whole H.264 picture is a B-picture.
fn b_picture(data: &[u8]) -> bool {
    data.windows(4).position(|w| w[..3] == [0, 0, 1] && matches!(w[3] & 31, 1..=5)).is_some_and(|at| crate::avc::b_slice(&data[at + 3..]))
}

pub struct StreamPictures {
    frames: Box<Frames>,
    stored: Option<Stored>,
    /// For the others: one picture at a time.
    cutter: Cutter,
    /// The times given to the decoder and not come out yet, as it has them.
    given: VecDeque<i64>,
    mft: IMFTransform,
    provides_samples: bool,
    out_size: u32,
    /// Of the last picture given.
    pub info: VideoInfo,
    /// Of those being decoded.
    now: VideoInfo,
    ready: Waiting,
    ended: bool,
    /// Nothing was given to the decoder since the start or a seek.
    fresh: bool,
    /// The time of the key frame decoding began with, as the decoder has it, until it comes out.
    /// What comes before it is made from pictures that aren't there: FFmpeg shows none of it
    /// (h264_slice.c `h264_select_output_picture`), Windows some.
    key: Option<Option<i64>>,
    /// Whether a picture came since the start, and what Windows refused before.
    decoded: bool,
    refused: Option<anyhow::Error>,
}

// SAFETY: used from one thread at a time; MF objects live in the MTA.
unsafe impl Send for StreamPictures {}

impl StreamPictures {
    /// `Ok(None)` for other files and codecs.
    pub fn open(path: &Path) -> Result<Option<StreamPictures>> {
        let (frames, rate) = match Frames::open_video(path)? {
            Some(f) => (f, None),
            None => match Frames::open_avi_video(path)? {
                Some((f, rate)) => (f, Some(rate)),
                None => match Frames::open_flv_video(path)? {
                    Some(f) => (f, None),
                    None => return Ok(None),
                },
            },
        };
        if !matches!(frames.format, Format::Video("h264")) {
            return Ok(None);
        }
        let start = crate::demux::es::video_start(path);
        startup()?;
        crate::decode::check_system_has("h264")?;
        let colour = crate::play::stream_facts(path).1.0;
        let info = VideoInfo {
            width: 0,
            height: 0,
            coded_width: 0,
            coded_height: 0,
            stride: 0,
            offset_x: 0,
            offset_y: 0,
            fps: rate.or_else(|| start.and_then(|s| crate::colour::h264_rate(&s.first).or_else(|| crate::colour::h264_rate(&s.extradata)))),
            bt709: colour.is_some_and(|c| c.matrix == 1),
            full_range: colour.and_then(|c| c.full_range).unwrap_or(false),
            codec: "h264".into(),
        };
        // SAFETY: MF enumerates and creates the decoder; every result is checked.
        let mft = unsafe {
            let mut all = Vec::new();
            for subtype in [MFVideoFormat_H264_ES, MFVideoFormat_H264] {
                let input = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Video, guidSubtype: subtype };
                all.extend(transforms(MFT_CATEGORY_VIDEO_DECODER, MFT_ENUM_FLAG_SYNCMFT | MFT_ENUM_FLAG_SORTANDFILTER, Some(&input), None).context("listing video decoders")?);
            }
            let mut last = anyhow!("Windows has no H.264 decoder");
            all.into_iter()
                .find_map(|a| {
                    let made = a.ActivateObject::<IMFTransform>().map_err(Into::into).and_then(|mft| {
                        // Pieces of the stream as they come, which may begin and end in a picture.
                        let t = MFCreateMediaType()?;
                        t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
                        t.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_H264_ES)?;
                        if let Some((n, d)) = info.fps {
                            // What it gives pictures without a time of their own.
                            t.SetUINT64(&MF_MT_FRAME_RATE, (n as u64) << 32 | d as u64)?;
                        }
                        mft.SetInputType(0, &t, 0).context("the H.264 decoder refused the stream")?;
                        Ok(mft)
                    });
                    made.map_err(|e: anyhow::Error| last = e).ok()
                })
                .ok_or(last)?
        };
        let stored = rate.map(|_| Stored { times: VecDeque::new(), pairs: Pairs::of_stream(path), sets: sets_at_start(path, false), lead: false, before: Vec::new(), more: true, first: true });
        let mut p = StreamPictures { frames: Box::new(frames), stored, cutter: Cutter::default(), given: VecDeque::new(), mft, provides_samples: false, out_size: 0, now: info.clone(), info, ready: Waiting::new(), ended: false, fresh: true, key: None, decoded: false, refused: None };
        // (It may offer a format before it has seen the stream, and wants one set then.)
        let _ = p.choose_output();
        // SAFETY: valid decoder.
        unsafe {
            p.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
            p.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
        }
        while (p.ready.list.len() < 2 || !p.ready.ready()) && !p.ended {
            p.step()?;
        }
        let Some(first) = p.ready.list.front() else { return Err(p.refused.unwrap_or_else(|| anyhow!("no picture came out"))) };
        let first_info = first.2.clone();
        p.info.fps = p.info.fps.or_else(|| {
            let apart = p.ready.list.get(1)?.1 - first.1;
            let r = (apart > 0.0).then(|| crate::convert::snap_rate(crate::types::Rational::new((90_000.0 / apart).round() as i64, 90_000)))?;
            Some((r.num as u32, r.den as u32))
        });
        p.now.fps = p.info.fps;
        let before = -first.1;
        p.info = VideoInfo { fps: p.info.fps, ..first_info };
        if p.frames.begin_before(path, before) {
            p.seek(0.0)?;
        }
        Ok(Some(p))
    }

    pub fn is_avi(&self) -> bool {
        self.stored.is_some()
    }

    /// Seconds.
    pub fn duration(&self) -> Option<f64> {
        self.frames.duration.map(|d| d + self.info.frame())
    }

    /// The next picture (see [`StreamPictures::info`]) and its time, `None` at the end.
    pub fn next(&mut self) -> Result<Option<(Vec<u8>, f64)>> {
        while !self.ended && !self.ready.ready() {
            self.step()?;
        }
        if self.ended {
            self.ready.settle();
        }
        match self.ready.list.pop_front() {
            Some((data, time, info)) => {
                self.info = VideoInfo { fps: self.info.fps, ..info };
                Ok(Some((data, time)))
            }
            None if !self.decoded => self.refused.take().map_or(Ok(None), Err),
            None => Ok(None),
        }
    }

    /// Goes to the last key frame at or before `secs`.
    pub fn seek(&mut self, secs: f64) -> Result<()> {
        // SAFETY: valid decoder.
        unsafe {
            self.mft.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0)?;
            self.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
        }
        self.ready = Waiting::new();
        self.fresh = true;
        self.key = None;
        self.cutter.clear();
        self.given.clear();
        if let Some(s) = &mut self.stored {
            s.clear();
            s.lead = secs > 0.0;
        }
        // (Not ended by the length the stamps say: where only some pictures have one, as H.264 in
        // an MPEG stream that was cut, it can be far too short. The pictures say where they end.)
        self.ended = false;
        self.frames.seek(secs)
    }

    /// Decodes another piece, or what is left at the end.
    fn step(&mut self) -> Result<()> {
        let Some((mut data, time)) = self.frames.next()? else {
            self.ended = true;
            // A mark between two pictures: nothing more belongs to the last.
            let given = self.give_cut(true).and_then(|()| self.give(&[0, 0, 0, 1, 9, 0xF0], None));
            // SAFETY: valid decoder.
            unsafe {
                self.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0)?;
                self.mft.ProcessMessage(MFT_MESSAGE_COMMAND_DRAIN, 0)?;
            }
            return given.and_then(|()| self.collect().map(|_| ())).or_else(|e| self.pass_over(e));
        };
        if let Some(s) = &mut self.stored {
            if data.is_empty() {
                return Ok(());
            }
            s.given(&data, time);
            if std::mem::take(&mut s.lead)
                && let Some(sets) = &s.sets
            {
                data.splice(..0, sets.iter().copied());
            }
            self.ready.from = if self.fresh { time } else { self.ready.from };
            self.fresh = false;
            return self.give(&data, Some(time)).or_else(|e| self.pass_over(e));
        }
        if std::mem::take(&mut self.fresh) {
            // From the key frame on. The time is that of the first picture beginning in the piece,
            // which may be another, or there is none.
            let mut other = false;
            let key = data.windows(5).position(|w| {
                let kind = if w[..3] == [0, 0, 1] { w[3] & 31 } else { 0 };
                // (A slice's first bit says that it begins with the first block.)
                other |= (1..=5).contains(&kind) && w[4] & 0x80 != 0;
                kind == 7
            });
            data.drain(..key.unwrap_or(0));
            self.ready.from = time;
            if key.is_some() && (other || !self.frames.stamped()) {
                self.cutter.push(&data, f64::NAN);
                return self.give_cut(false);
            }
        }
        self.cutter.push(&data, time);
        self.give_cut(false)
    }

    /// Gives the decoder the pictures that are whole now. `ended`: the last one too.
    fn give_cut(&mut self, ended: bool) -> Result<()> {
        while let Some((data, time)) = self.cutter.next(ended) {
            self.give(&data, time.filter(|t| !t.is_nan())).or_else(|e| self.pass_over(e))?;
        }
        Ok(())
    }

    /// A damaged piece: what follows may be good, as FFmpeg takes it.
    fn pass_over(&mut self, e: anyhow::Error) -> Result<()> {
        log::debug!("{}: {e:#}", self.info.codec);
        self.refused.get_or_insert(e);
        Ok(())
    }

    fn give(&mut self, data: &[u8], time: Option<f64>) -> Result<()> {
        if data.is_empty() {
            return Ok(());
        }
        // SAFETY: a sample with one memory buffer, handed to the decoder.
        let s = unsafe {
            let buf = MFCreateMemoryBuffer(data.len() as u32)?;
            let mut p = std::ptr::null_mut();
            buf.Lock(&mut p, None, None)?;
            std::ptr::copy_nonoverlapping(data.as_ptr(), p, data.len());
            buf.Unlock()?;
            buf.SetCurrentLength(data.len() as u32)?;
            let s = MFCreateSample()?;
            s.AddBuffer(&buf)?;
            let at = time.map(|t| ((t * 1e7).round() as i64).saturating_add(EARLY));
            self.key.get_or_insert(at);
            if let Some(t) = at {
                s.SetSampleTime(t)?;
                self.given.push_back(t);
                if self.given.len() > 4 * UNTIMED {
                    self.given.pop_front();
                }
            }
            s
        };
        loop {
            let call = crate::stuck::call("decoding");
            // SAFETY: valid decoder and sample.
            let taken = unsafe { self.mft.ProcessInput(0, &s, 0) };
            drop(call);
            match taken {
                Ok(()) => return self.collect().map(|_| ()),
                Err(e) if e.code() == MF_E_NOTACCEPTING => {
                    if !self.collect()? {
                        bail!("the decoder takes nothing more");
                    }
                }
                Err(e) => return Err(e).context("decoding"),
            }
        }
    }

    /// NV12, as the decoder now gives it.
    fn choose_output(&mut self) -> Result<()> {
        // SAFETY: valid decoder and types.
        unsafe {
            let t = (0..).map_while(|i| self.mft.GetOutputAvailableType(0, i).ok()).find(|t| t.GetGUID(&MF_MT_SUBTYPE) == Ok(MFVideoFormat_NV12)).ok_or_else(|| anyhow!("no NV12 pictures"))?;
            self.mft.SetOutputType(0, &t, 0)?;
            let info = self.mft.GetOutputStreamInfo(0)?;
            self.provides_samples = info.dwFlags & (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32 | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES.0 as u32) != 0;
            self.out_size = info.cbSize;
            let (fps, bt709, full_range) = (self.now.fps, self.now.bt709, self.now.full_range);
            self.now = VideoInfo { fps, bt709, full_range, ..super::decode::picture_format(&t, self.now.codec.clone())? };
        }
        Ok(())
    }

    /// Takes every picture that is done. Returns whether any output sample was produced
    /// (including open-GOP frames that were skipped).
    fn collect(&mut self) -> Result<bool> {
        let mut changes = 0;
        let mut got = false;
        loop {
            // SAFETY: the output buffer and sample are valid for the call.
            unsafe {
                let sample = if self.provides_samples {
                    None
                } else {
                    let s = MFCreateSample()?;
                    s.AddBuffer(&MFCreateMemoryBuffer(self.out_size.max(1))?)?;
                    Some(s)
                };
                let mut b = [MFT_OUTPUT_DATA_BUFFER { dwStreamID: 0, pSample: ManuallyDrop::new(sample), dwStatus: 0, pEvents: ManuallyDrop::new(None) }];
                let mut status = 0;
                let call = crate::stuck::call("decoding");
                let r = self.mft.ProcessOutput(0, &mut b, &mut status);
                drop(call);
                let sample = ManuallyDrop::take(&mut b[0].pSample);
                drop(ManuallyDrop::take(&mut b[0].pEvents));
                match r {
                    Ok(()) => {}
                    Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return Ok(got),
                    Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                        changes += 1;
                        if changes > 8 {
                            bail!("the decoder keeps changing what it gives");
                        }
                        self.choose_output()?;
                        continue;
                    }
                    Err(e) => return Err(e).context("decoding"),
                }
                let Some(sample) = sample else { return Ok(got) };
                got = true;
                // (Without one it counts from 0.)
                let told = sample.GetSampleTime().ok().filter(|t| *t > EARLY / 2);
                let at = told;
                let secs = told.map(|t| (t - EARLY) as f64 / 1e7);
                if let (Some(s), Some(t)) = (&self.stored, secs)
                    && s.before.iter().any(|b| (b - t).abs() < 1e-5)
                {
                    self.decoded = true;
                    continue;
                }
                let told = match &mut self.stored {
                    Some(s) => s.shown(secs, self.now.frame()),
                    // (The others are Windows' guesses.)
                    None => told.and_then(|t| self.given.iter().position(|g| *g == t)).and_then(|i| self.given.remove(i)).and(secs),
                };
                let mb = sample.ConvertToContiguousBuffer()?;
                let (mut p, mut len) = (std::ptr::null_mut(), 0u32);
                mb.Lock(&mut p, None, Some(&mut len))?;
                let data = if p.is_null() || len == 0 { Vec::new() } else { std::slice::from_raw_parts(p, len as usize).to_vec() };
                mb.Unlock()?;
                let need = self.now.stride as usize * self.now.coded_height as usize * 3 / 2;
                if data.len() < need {
                    bail!("a picture of {} bytes, {need} expected", data.len());
                }
                self.decoded = true;
                if let (Some(Some(key)), Some(t)) = (self.key, at) {
                    if t < key {
                        continue;
                    }
                    self.key = Some(None);
                }
                self.ready.push(data, told, self.now.clone());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info() -> VideoInfo {
        VideoInfo { width: 2, height: 2, coded_width: 2, coded_height: 2, stride: 2, offset_x: 0, offset_y: 0, fps: Some((25, 1)), bt709: false, full_range: false, codec: "h264".into() }
    }

    /// Takes what can be given, as `next` does.
    fn given(w: &mut Waiting) -> Vec<f64> {
        std::iter::from_fn(|| w.ready().then(|| (w.list.pop_front().unwrap().1 * 1000.0).round() / 1000.0)).collect()
    }

    /// Pictures without a time get theirs from the next one that has one.
    #[test]
    fn a_later_time_tells_the_earlier_ones() {
        let mut w = Waiting { from: 5.0, ..Waiting::new() };
        for told in [None, None, Some(5.2), None] {
            assert!(told.is_some() || w.last.is_some() || given(&mut w).is_empty());
            w.push(Vec::new(), told, info());
        }
        assert_eq!(given(&mut w), [5.12, 5.16, 5.2, 5.24]);
    }

    /// A decoder that never tells a time doesn't have a whole file wait in memory.
    #[test]
    fn pictures_without_any_time_do_not_pile_up() {
        let mut w = Waiting { from: 2.0, ..Waiting::new() };
        let (mut times, mut most) = (Vec::new(), 0);
        for _ in 0..1000 {
            w.push(Vec::new(), None, info());
            most = most.max(w.list.len());
            times.extend(given(&mut w));
        }
        assert!(most <= UNTIMED + 1, "{most} waited");
        assert_eq!(times, (0..1000).map(|n| 2.0 + n as f64 / 25.0).map(|t| (t * 1000.0f64).round() / 1000.0).collect::<Vec<_>>());
        // Fewer than that are settled at the end.
        let mut w = Waiting { from: 2.0, ..Waiting::new() };
        w.push(Vec::new(), None, info());
        assert!(!w.ready());
        w.settle();
        assert_eq!(given(&mut w), [2.0]);
    }
}
