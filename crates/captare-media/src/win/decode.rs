//! Decoding any video or sound file Windows can play, with Media Foundation's Source Reader:
//! pictures as NV12 (converted by our own swscale port afterwards, so colours come out as
//! FFmpeg's did) and sound as 32-bit float. In place of FFmpeg's demuxers and decoders for the
//! thumbnails, the player and the converter's input.

use anyhow::{Context, Result, anyhow, bail};
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::core::{GUID, HSTRING};

use super::mft::startup;
use crate::types::{Codec, TrackKind};
use crate::demux::start::Start;
use crate::stream_sound::StreamSound;
pub use crate::decode::{AudioInfo, Picture, Pixels, UndecodableSound, UndecodableVideo, VideoInfo};

const VIDEO: u32 = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;
const AUDIO: u32 = MF_SOURCE_READER_FIRST_AUDIO_STREAM.0 as u32;
const SOURCE: u32 = MF_SOURCE_READER_MEDIASOURCE.0 as u32;

pub struct Reader {
    /// For messages.
    name: String,
    file: std::path::PathBuf,
    reader: Option<IMFSourceReader>,
    pub video: Option<VideoInfo>,
    pub audio: Option<AudioInfo>,
    /// Seconds, when known.
    pub duration: Option<f64>,
    video_done: bool,
    audio_done: bool,
    /// Seconds to take off every time Windows gives: an MP4's edit list, which Windows is not
    /// shown (see [`super::stream`]).
    video_shift: f64,
    audio_shift: f64,
    /// Seconds of sound before 0 (the encoder's priming) when read from the start.
    audio_lead: f64,
    /// Sound samples (per channel) still to drop from the start: the encoder's priming.
    audio_skip: u64,
    /// Where each track ends (seconds, after the shift), from the edit list.
    video_end: Option<f64>,
    /// Sound samples (per channel) still allowed out.
    audio_left: Option<u64>,
    /// After a seek: how much is left depends on where the first block lands.
    audio_landed: bool,
    audio_len: Option<f64>,
    /// Whether Windows has decoded a picture yet.
    pictured: bool,
    /// What Windows calls the file's video, decoded or not.
    video_codec: Option<String>,
    sound_codec: Option<String>,
    /// Sound from our own demuxer and decoders (MP4/MKV/WebM), trimmed as FFmpeg trims it.
    packet_sound: Option<PacketSound>,
    /// The file's sound has one channel, and Windows makes two of it.
    doubled: bool,
    /// Sound of other containers by our own decoders.
    stream_sound: Option<StreamSound>,
    /// Where an MPEG stream's or an FLV's times start (the shifts above take it off).
    start: Option<Start>,
    /// The last picture's time in such a stream, as Windows gave it, and how many pictures in a
    /// row it has given too late.
    given: Option<f64>,
    late: u32,
    /// The time of the last picture given out, and how often its successors were looked for
    /// after an end that came too soon.
    shown: Option<f64>,
    again: u32,
    /// Read while looking for the start of the times, or the place to land on.
    first_picture: Option<Picture>,
    keys: crate::demux::es::Keys,
    /// The picture after the last one given, when it had to be looked at (`None` inside: there
    /// is none).
    peeked: Option<Option<(Vec<u8>, f64)>>,
    first_sound: Option<(Vec<f32>, f64)>,
    /// The pictures of an MP4 whose edit list has several parts.
    plan: Option<Plan>,
    /// Pictures by our own decoders, where Windows has none.
    #[cfg(feature = "worker")]
    soft: Option<crate::soft::SoftPictures>,
}

/// What an edit list of several parts plays: each part's pictures as (the time in the file,
/// the time they are shown at), in seconds.
struct Plan {
    edits: Vec<Vec<(f64, f64)>>,
    /// The part and the picture in it that come next.
    at: (usize, usize),
    /// Windows' reader is somewhere else.
    jump: bool,
}

// SAFETY: used from one thread at a time; MF objects are free-threaded (MTA).
unsafe impl Send for Reader {}

fn fourcc_name(g: &GUID) -> String {
    let d = g.data1.to_le_bytes();
    if d.iter().all(|b| b.is_ascii_graphic()) { String::from_utf8_lossy(&d).trim().to_string() } else { format!("{:08x}", g.data1) }
}

/// `\\?\C:\x` as `C:\x` and `\\?\UNC\host\x` as `\\host\x`: Media Foundation reads its
/// argument as a URL and cannot open a verbatim path (what `canonicalize` gives).
fn plain_path(p: &std::path::Path) -> std::path::PathBuf {
    let s = p.to_string_lossy();
    if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
        return format!(r"\\{rest}").into();
    }
    match s.strip_prefix(r"\\?\") {
        Some(rest) if rest.as_bytes().get(1) == Some(&b':') => rest.into(),
        _ => p.to_path_buf(),
    }
}

/// Whether a file's sound is FLAC, or Vorbis in Matroska. When ours can't read it, it is damaged,
/// and Windows' FLAC decoder goes on forever with some of those.
fn never_by_windows(path: &std::path::Path) -> bool {
    use std::io::Read;
    let mut head = [0; 4];
    if std::fs::File::open(path).and_then(|mut f| f.read_exact(&mut head)).is_ok() && &head == b"fLaC" {
        return true;
    }
    let Ok(Some(d)) = crate::demux::any::Demuxer::open(path) else { return false };
    d.tracks().iter().find(|t| t.is_audio()).is_some_and(|t| matches!(t.codec, Codec::Flac | Codec::Vorbis))
}

impl Reader {
    fn mf(&self) -> Result<&IMFSourceReader> {
        self.reader.as_ref().ok_or_else(|| anyhow!("no Media Foundation reader"))
    }

    /// Open `path`, decoding pictures and/or sound.
    pub fn open(path: &std::path::Path, video: bool, audio: bool) -> Result<Reader> {
        startup()?;
        let packet_sound = if audio {
            match PacketSound::open(path) {
                Ok(p) => p,
                Err(e) => {
                    log::debug!("{}: sound from packets failed ({e:#}); Windows reads it", path.display());
                    None
                }
            }
        } else {
            None
        };
        let stream_sound = if audio && packet_sound.is_none() {
            StreamSound::open(path).unwrap_or_else(|e| {
                log::debug!("{}: {e:#}; Windows reads the sound", path.display());
                None
            })
        } else {
            None
        };
        let mf_audio = audio && packet_sound.is_none() && stream_sound.is_none() && !never_by_windows(path);
        // Deeper pictures than the 8-bit 4:2:0 Windows gives are decoded here in any case.
        #[cfg(feature = "worker")]
        let ours = video && crate::soft::deeper_file(path);
        #[cfg(not(feature = "worker"))]
        let ours = false;
        // Only packet sound: no Media Foundation reader needed, but for the length.
        let (mut r, failed) = match Self::open_mf(path, video && !ours, mf_audio) {
            Ok(r) => (r, None),
            Err(e) => (Reader::empty(None), Some(e)),
        };
        r.name = path.display().to_string();
        r.file = path.to_path_buf();
        #[cfg(feature = "worker")]
        if video && r.video.is_none() {
            match crate::soft::SoftPictures::open(path) {
                Ok(Some(p)) => {
                    log::debug!("{}: {} is not decoded by Windows here", path.display(), p.info.codec);
                    r.video = Some(p.info.clone());
                    r.duration = r.duration.or(p.duration());
                    r.soft = Some(p);
                }
                Ok(None) => {}
                Err(e) => log::warn!("{}: {e:#}", path.display()),
            }
        }
        if let Some(p) = packet_sound {
            r.audio = Some(p.info.clone());
            r.duration = r.duration.or(p.duration);
            r.packet_sound = Some(p);
        }
        if let Some(s) = stream_sound {
            r.audio = Some(s.info.clone());
            r.duration = s.duration_of(r.duration);
            r.stream_sound = Some(s);
        }
        if video && r.video.is_none()
            && let Some(codec) = crate::decode::video_codec(path).or(r.video_codec.take())
        {
            let e = UndecodableVideo { codec };
            if r.audio.is_none() {
                return Err(anyhow::Error::new(e).context(path.display().to_string()));
            }
            log::warn!("{}: {e}; only its sound can be used", path.display());
        }
        if audio && r.audio.is_none()
            && let Some(codec) = crate::decode::sound_codec(path).or(r.sound_codec.take())
        {
            let e = UndecodableSound { codec };
            if r.video.is_none() {
                return Err(anyhow::Error::new(e).context(path.display().to_string()));
            }
            log::warn!("{}: {e}; only its pictures can be used", path.display());
        }
        if r.video.is_none() && r.audio.is_none() {
            return Err(failed.unwrap_or_else(|| anyhow!("{} has nothing Windows can decode", path.display())));
        }
        Ok(r)
    }

    /// Nothing selected, nothing read.
    fn empty(reader: Option<IMFSourceReader>) -> Reader {
        Reader {
            name: String::new(),
            file: Default::default(),
            reader,
            video: None,
            audio: None,
            duration: None,
            video_done: true,
            audio_done: true,
            video_shift: 0.0,
            audio_shift: 0.0,
            audio_lead: 0.0,
            audio_skip: 0,
            video_end: None,
            audio_left: None,
            audio_landed: false,
            audio_len: None,
            pictured: false,
            video_codec: None,
            sound_codec: None,
            packet_sound: None,
            doubled: false,
            stream_sound: None,
            start: None,
            given: None,
            late: 0,
            shown: None,
            again: 0,
            first_picture: None,
            keys: Default::default(),
            peeked: None,
            first_sound: None,
            plan: None,
            #[cfg(feature = "worker")]
            soft: None,
        }
    }

    /// Whether Media Foundation decodes the pictures and the sound (not our own decoders).
    fn mf_streams(&self) -> (bool, bool) {
        #[cfg(feature = "worker")]
        let ours = self.soft.is_some();
        #[cfg(not(feature = "worker"))]
        let ours = false;
        (self.video.is_some() && !ours, self.audio.is_some() && self.packet_sound.is_none() && self.stream_sound.is_none())
    }

    fn open_mf(path: &std::path::Path, video: bool, audio: bool) -> Result<Reader> {
        Self::open_ended(path, video, audio, None)
    }

    /// [`Reader::open_mf`] of a transport stream with the packets `end` behind it.
    fn open_ended(path: &std::path::Path, video: bool, audio: bool, end: Option<&[u8]>) -> Result<Reader> {
        let abs = plain_path(&std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf()));
        // SAFETY: Media Foundation calls with valid arguments; every result is checked.
        unsafe {
            match Self::open_with(path, &abs, video, audio, false, end) {
                Ok(r) if !video || r.video.is_some() => return Ok(r),
                Ok(_) | Err(_) => {}
            }
            // The decoder gives no NV12 by itself: let the reader's video processor convert.
            Self::open_with(path, &abs, video, audio, true, end)
        }
    }

    unsafe fn open_with(path: &std::path::Path, abs: &std::path::Path, video: bool, audio: bool, processing: bool, end: Option<&[u8]>) -> Result<Reader> {
        // SAFETY: Media Foundation calls with valid arguments; every result is checked.
        unsafe {
            let mut attrs = None;
            MFCreateAttributes(&mut attrs, 2)?;
            let attrs = attrs.ok_or_else(|| anyhow!("no attributes"))?;
            if processing {
                attrs.SetUINT32(&MF_SOURCE_READER_ENABLE_ADVANCED_VIDEO_PROCESSING, 1)?;
            }
            let edits = mp4_edits(abs).unwrap_or_default();
            let reader = if let Some(end) = end {
                MFCreateSourceReaderFromByteStream(&super::stream::ended_ts(abs, end.to_vec())?, &attrs)
            } else if edits.boxes.is_empty() {
                MFCreateSourceReaderFromURL(&HSTRING::from(abs.as_os_str()), &attrs).or_else(|e| {
                    // A short MPEG file without sound (see stream.rs).
                    let end = crate::demux::es::end_of_pictures(abs).ok_or_else(|| e.clone())?;
                    let padded = super::stream::padded_mpeg(abs, end).map_err(|_| e)?;
                    MFCreateSourceReaderFromByteStream(&padded, &attrs)
                })
            } else {
                MFCreateSourceReaderFromByteStream(&super::stream::without_edit_lists(abs, edits.boxes)?, &attrs)
            }
            .with_context(|| format!("Windows cannot open {}", path.display()))?;
            reader.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false)?;
            let mut r = Reader { video_done: !video, audio_done: !audio, ..Reader::empty(Some(reader)) };
            if video {
                r.video_codec = r.mf()?.GetNativeMediaType(VIDEO, 0).and_then(|t| t.GetGUID(&MF_MT_SUBTYPE)).ok().map(|g| crate::decode::codec_name(&fourcc_name(&g)));
            }
            if video && r.mf()?.SetStreamSelection(VIDEO, true).is_ok() {
                r.video = r.setup_video().map_err(|e| log::debug!("no pictures from {}: {e:#}", path.display())).ok();
                if r.video.is_none() {
                    let _ = r.mf()?.SetStreamSelection(VIDEO, false);
                    r.video_done = true;
                }
            }
            if audio {
                r.sound_codec = r.mf()?.GetNativeMediaType(AUDIO, 0).and_then(|t| t.GetGUID(&MF_MT_SUBTYPE)).ok().map(|g| crate::decode::codec_name(&fourcc_name(&g)));
            }
            if audio && r.mf()?.SetStreamSelection(AUDIO, true).is_ok() {
                r.audio = r.setup_audio().map_err(|e| log::debug!("no sound from {}: {e:#}", path.display())).ok();
                if r.audio.is_none() {
                    let _ = r.mf()?.SetStreamSelection(AUDIO, false);
                    r.audio_done = true;
                }
            }
            if let Ok(v) = r.mf()?.GetPresentationAttribute(SOURCE, &MF_PD_DURATION) {
                let d: u64 = u64::try_from(&v).unwrap_or(0);
                if d > 0 {
                    r.duration = Some(d as f64 / 1e7);
                }
            }
            r.video_shift = video_shift(abs, edits.video);
            r.audio_shift = edits.audio.start - edits.audio.delay;
            r.audio_lead = edits.audio.start;
            r.video_end = edits.video.len.map(|l| edits.video.start + l - r.video_shift);
            r.audio_len = edits.audio.len;
            r.find_start(abs);
            if video && r.video.is_some() && r.audio.is_none() {
                r.plan = plan(abs);
            }
            if let Some(a) = &r.audio {
                r.audio_skip = (r.audio_lead * a.sample_rate as f64).round() as u64;
                r.audio_left = r.audio_len.map(|l| (l * a.sample_rate as f64).round() as u64);
            }
            Ok(r)
        }
    }

    /// Where the times of a stream that doesn't start at 0 start, for Windows' reader.
    fn find_start(&mut self, path: &std::path::Path) {
        let Some(s) = crate::demux::start::start(path) else { return };
        let shift = if self.video.is_some()
            && let Some(v) = s.video
        {
            match self.read(VIDEO) {
                Ok(Some((data, t))) => {
                    self.pictured = true;
                    self.first_picture = Some(Picture { pixels: Pixels::Nv12(data), time: v });
                    t - v
                }
                _ => return,
            }
        } else if self.audio.is_some()
            && let Some(a) = s.audio
        {
            match self.read(AUDIO) {
                Ok(Some((data, t))) => {
                    self.first_sound = Some((floats(&data), a));
                    t - a
                }
                _ => return,
            }
        } else {
            return;
        };
        (self.video_shift, self.audio_shift) = (shift, shift);
        let frame = self.video.as_ref().and_then(|v| v.fps).map_or(0.0, |f| f.1 as f64 / f.0 as f64);
        self.duration = [s.video_last.map(|t| t + frame), s.audio_last].into_iter().flatten().reduce(f64::max).or(self.duration);
        self.start = Some(s);
    }

    /// [`Reader::seek`] in a stream where Windows lands too late as often as not: look at where
    /// it landed, and try earlier until the first picture (or sound) is not after `secs`.
    fn seek_stream(&mut self, secs: f64, video: bool, audio: bool) -> Result<()> {
        (self.first_picture, self.first_sound) = (None, None);
        (self.given, self.late, self.peeked) = (None, 0, None);
        (self.shown, self.again) = (None, 0);
        (self.video_done, self.audio_done) = (!video, !audio);
        if self.duration.is_some_and(|d| secs >= d) {
            (self.video_done, self.audio_done) = (true, true);
            return Ok(());
        }
        let secs = if video { self.keys.before(&self.file, secs) } else { secs };
        for earlier in crate::demux::start::EARLIER {
            let from = secs - earlier;
            let start = secs <= 0.0 || from <= 0.0;
            let pos = PROPVARIANT::from(if start { 0 } else { ((from + self.video_shift).max(0.0) * 1e7) as i64 });
            // SAFETY: valid reader and position.
            if let Err(e) = unsafe { self.mf()?.SetCurrentPosition(&GUID::zeroed(), &pos) } {
                if start {
                    return Err(e).context("seeking");
                }
                continue;
            }
            let stream = if video { VIDEO } else { AUDIO };
            let got = self.read(stream);
            let Some((data, t)) = (if start { got? } else { got.ok().flatten() }) else {
                if start {
                    (self.video_done, self.audio_done) = (true, true);
                    return Ok(());
                }
                continue;
            };
            let time = t - self.video_shift;
            if !start && time > secs {
                continue;
            }
            // Windows may not go all the way back; a reader that was just opened is there.
            if start && video && time > self.start.as_ref().and_then(|s| s.video).unwrap_or(0.0) + 0.1 {
                let new = Self::open_mf(&self.file, video, audio)?;
                (self.reader, self.first_picture, self.first_sound) = (new.reader, new.first_picture, new.first_sound);
                return Ok(());
            }
            if video {
                self.first_picture = Some(Picture { pixels: Pixels::Nv12(data), time });
            } else {
                self.first_sound = Some((floats(&data), time));
            }
            return Ok(());
        }
        Ok(())
    }

    /// In MPEG streams a picture now and then gets the time of one several further on. The next
    /// one tells: it is back in the row.
    fn in_row(&mut self, time: f64) -> Result<f64> {
        let frame = self.start.and(self.video.as_ref()).filter(|v| v.codec.starts_with("mpeg")).and_then(|v| v.fps).map(|f| f.1 as f64 / f.0 as f64);
        let (Some(frame), Some(before)) = (frame, self.given) else { return Ok(time) };
        if time - before < frame * 2.5 {
            return Ok(time);
        }
        let next = self.read(VIDEO)?;
        let back = next.as_ref().is_some_and(|n| (n.1 - self.video_shift - before - 2.0 * frame).abs() < frame / 2.0);
        self.peeked = Some(next);
        Ok(if back { before + frame } else { time })
    }

    /// In MPEG program streams, where not every picture has a stamp of its own, Windows gives
    /// some pictures in a row one picture too late: the time skips one, and stands still at the
    /// end of the row.
    fn on_time(&mut self, time: f64) -> f64 {
        /// A longer row is a picture that is missing.
        const MOST: u32 = 30;
        let Some(frame) = self.start.and(self.video.as_ref()).filter(|v| v.codec.starts_with("mpeg")).and_then(|v| v.fps).map(|f| f.1 as f64 / f.0 as f64) else { return time };
        let step = self.given.replace(time).map_or(1.0, |g| (time - g) / frame);
        if (step - 2.0).abs() < 0.1 {
            self.late = 1;
        } else if self.late > 0 {
            self.late = if (step - 1.0).abs() < 0.1 && self.late < MOST { self.late + 1 } else { 0 };
        }
        if self.late > 0 { time - frame } else { time }
    }

    /// The next picture of a [`Plan`].
    fn next_planned(&mut self) -> Result<Option<(Vec<u8>, f64)>> {
        // Windows' times are the file's, but for rounding.
        const NEAR: f64 = 1e-3;
        loop {
            let Some(plan) = &mut self.plan else { return Ok(None) };
            let (part, i) = plan.at;
            let Some(edit) = plan.edits.get(part) else { return Ok(None) };
            if std::mem::take(&mut plan.jump) {
                let pos = PROPVARIANT::from((edit[i].0.max(0.0) * 1e7) as i64);
                // SAFETY: valid reader and position.
                unsafe { self.mf()?.SetCurrentPosition(&GUID::zeroed(), &pos) }.context("seeking")?;
            }
            let got = self.read(VIDEO)?;
            let Some(plan) = &mut self.plan else { return Ok(None) };
            let edit = &plan.edits[part];
            let after = match &got {
                Some((_, t)) => edit[i..].iter().position(|p| p.0 > t - NEAR).map(|n| i + n),
                None => None,
            };
            let next = |plan: &mut Plan| (plan.at, plan.jump) = ((part + 1, 0), true);
            match (got, after) {
                (Some((data, t)), Some(n)) if edit[n].0 < t + NEAR => {
                    let shown = edit[n].1;
                    if n + 1 < edit.len() { plan.at.1 = n + 1 } else { next(plan) }
                    return Ok(Some((data, shown)));
                }
                // Before the part, or a picture it leaves out.
                (Some(_), Some(_)) => {}
                _ => next(plan),
            }
        }
    }

    unsafe fn setup_video(&mut self) -> Result<VideoInfo> {
        // SAFETY: valid reader; media types made here.
        unsafe {
            let native = self.mf()?.GetNativeMediaType(VIDEO, 0)?;
            let codec = crate::decode::codec_name(&fourcc_name(&native.GetGUID(&MF_MT_SUBTYPE)?));
            crate::decode::check_system_has(&codec)?;
            let t = MFCreateMediaType()?;
            t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            t.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12)?;
            self.mf()?.SetCurrentMediaType(VIDEO, None, &t).context("no NV12 pictures")?;
            self.describe_video(codec, &native)
        }
    }

    /// The picture format the reader gives now (after a change, without setting it again).
    unsafe fn describe_video(&self, codec: String, native: &IMFMediaType) -> Result<VideoInfo> {
        // SAFETY: valid reader; the blob is read into a struct of its size.
        unsafe {
            let cur = self.mf()?.GetCurrentMediaType(VIDEO)?;
            if cur.GetGUID(&MF_MT_SUBTYPE)? != MFVideoFormat_NV12 {
                bail!("the decoder switched away from NV12");
            }
            let size = cur.GetUINT64(&MF_MT_FRAME_SIZE)?;
            let (cw, ch) = ((size >> 32) as u32, size as u32);
            let stride = cur.GetUINT32(&MF_MT_DEFAULT_STRIDE).map(|s| s as i32).unwrap_or(cw as i32).unsigned_abs().max(cw);
            let (mut w, mut h, mut ox, mut oy) = (cw, ch, 0, 0);
            let mut area = MFVideoArea::default();
            let mut got = 0u32;
            if cur.GetBlob(&MF_MT_MINIMUM_DISPLAY_APERTURE, std::slice::from_raw_parts_mut((&mut area as *mut MFVideoArea).cast::<u8>(), std::mem::size_of::<MFVideoArea>()), Some(&mut got)).is_ok()
                && got as usize == std::mem::size_of::<MFVideoArea>()
                && area.Area.cx > 0
                && area.Area.cy > 0
            {
                ox = area.OffsetX.value.max(0) as u32;
                oy = area.OffsetY.value.max(0) as u32;
                w = (area.Area.cx as u32).min(cw - ox);
                h = (area.Area.cy as u32).min(ch - oy);
            }
            let fps = cur.GetUINT64(&MF_MT_FRAME_RATE).ok().map(|f| ((f >> 32) as u32, f as u32)).filter(|f| f.0 > 0 && f.1 > 0);
            let matrix = native.GetUINT32(&MF_MT_YUV_MATRIX).unwrap_or(0);
            let full = native.GetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE).unwrap_or(0) == MFNominalRange_0_255.0 as u32;
            Ok(VideoInfo {
                width: w,
                height: h,
                coded_width: cw,
                coded_height: ch,
                stride,
                offset_x: ox,
                offset_y: oy,
                fps,
                bt709: matrix == MFVideoTransferMatrix_BT709.0 as u32,
                full_range: full,
                codec,
            })
        }
    }

    unsafe fn setup_audio(&mut self) -> Result<AudioInfo> {
        // SAFETY: valid reader; media types made here.
        unsafe {
            let native = self.mf()?.GetNativeMediaType(AUDIO, 0)?;
            let codec = crate::decode::codec_name(&fourcc_name(&native.GetGUID(&MF_MT_SUBTYPE)?));
            crate::decode::check_system_has(&codec)?;
            let t = MFCreateMediaType()?;
            t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
            t.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_Float)?;
            self.mf()?.SetCurrentMediaType(AUDIO, None, &t).context("no float sound")?;
            let cur = self.mf()?.GetCurrentMediaType(AUDIO)?;
            let mut channels = cur.GetUINT32(&MF_MT_AUDIO_NUM_CHANNELS)? as u16;
            // FFmpeg gives MP2's one channel as it is (and the stereo mix of it is quieter).
            self.doubled = channels == 2 && native.GetUINT32(&MF_MT_AUDIO_NUM_CHANNELS) == Ok(1);
            if self.doubled {
                channels = 1;
            }
            Ok(AudioInfo { sample_rate: cur.GetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND)?, channels, channel_mask: 0, codec, mix: None })
        }
    }

    /// No pictures of this file are used: its sound then starts after a seek where FFmpeg's
    /// does without them.
    pub fn no_pictures(&mut self) {
        if let Some(p) = &mut self.packet_sound {
            p.demux.no_pictures();
        }
    }

    /// Go to `secs`: the reader lands on the keyframe before it; [`Reader::next_picture`] and
    /// [`Reader::next_sound`] then give what comes from there (callers drop what is before
    /// `secs`, as FFmpeg's accurate seeking does).
    pub fn seek(&mut self, secs: f64) -> Result<()> {
        if let Some(p) = &mut self.packet_sound {
            p.seek(secs)?;
        }
        if let Some(s) = &mut self.stream_sound {
            s.seek(secs)?;
        }
        #[cfg(feature = "worker")]
        if let Some(p) = &mut self.soft {
            p.seek(secs)?;
        }
        // Without a stream selected, Windows' reader refuses to seek.
        let (video, audio) = self.mf_streams();
        if !video && !audio {
            return Ok(());
        }
        if self.start.is_some() {
            return self.seek_stream(secs, video, audio);
        }
        if let Some(p) = &mut self.plan {
            // The last picture shown at or before `secs`.
            let all = p.edits.iter().enumerate().flat_map(|(k, e)| e.iter().enumerate().map(move |(i, t)| ((k, i), t.1)));
            p.at = all.filter(|(_, t)| *t <= secs + 1e-6).max_by(|a, b| a.1.total_cmp(&b.1)).map_or((0, 0), |(at, _)| at);
            p.jump = true;
            self.video_done = false;
            return Ok(());
        }
        let shift = if video { self.video_shift } else { self.audio_shift };
        // WMA's decoder gives nothing for the first block it gets.
        let early = if !video && self.audio.as_ref().is_some_and(|a| a.codec.starts_with("wma")) { 0.1 } else { 0.0 };
        let media = if secs <= 0.0 { 0.0 } else { (secs - early + shift).max(0.0) };
        if secs <= 0.0 {
            self.audio_skip = self.audio.as_ref().map_or(0, |a| (self.audio_lead * a.sample_rate as f64).round() as u64);
        } else {
            self.audio_skip = 0;
        }
        let rate = self.audio.as_ref().map_or(0.0, |a| a.sample_rate as f64);
        self.audio_left = self.audio_len.map(|l| (l * rate).round() as u64);
        self.audio_landed = secs > 0.0;
        let pos = PROPVARIANT::from((media * 1e7) as i64);
        // SAFETY: valid reader and position.
        if let Err(e) = unsafe { self.mf()?.SetCurrentPosition(&GUID::zeroed(), &pos) } {
            // Past the end, Windows' reader refuses (MF_E_INVALIDREQUEST); FFmpeg gives nothing.
            if self.duration.is_some_and(|d| secs >= d) {
                self.video_done = true;
                self.audio_done = true;
                return Ok(());
            }
            return Err(e).context("seeking");
        }
        self.video_done = !video;
        self.audio_done = !audio;
        Ok(())
    }

    fn read(&mut self, stream: u32) -> Result<Option<(Vec<u8>, f64)>> {
        loop {
            let (mut flags, mut ts, mut sample) = (0u32, 0i64, None);
            // SAFETY: valid reader and out pointers.
            unsafe { self.mf()?.ReadSample(stream, 0, None, Some(&mut flags), Some(&mut ts), Some(&mut sample)) }.context("decoding")?;
            if flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 {
                return Ok(None);
            }
            if flags & MF_SOURCE_READERF_ERROR.0 as u32 != 0 {
                bail!("the decoder failed");
            }
            if flags & MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED.0 as u32 != 0 && stream == VIDEO {
                let codec = self.video.as_ref().map(|v| v.codec.clone()).unwrap_or_default();
                // SAFETY: valid reader.
                let native = unsafe { self.mf()?.GetNativeMediaType(VIDEO, 0) }?;
                // SAFETY: valid reader and type.
                self.video = Some(unsafe { self.describe_video(codec, &native) }?);
            }
            // One channel announced as two, until the decoder has seen the sound.
            if flags & MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED.0 as u32 != 0
                && stream == AUDIO
                && let Some(a) = &mut self.audio
                && let Some(r) = &self.reader
            {
                // SAFETY: valid reader and type.
                unsafe {
                    let t = r.GetCurrentMediaType(AUDIO)?;
                    a.sample_rate = t.GetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND)?;
                    a.channels = t.GetUINT32(&MF_MT_AUDIO_NUM_CHANNELS)? as u16;
                    self.doubled &= a.channels == 2;
                    if self.doubled {
                        a.channels = 1;
                    }
                }
            }
            let Some(sample) = sample else { continue };
            // SAFETY: the sample's buffer is locked while copied.
            unsafe {
                let buf = sample.ConvertToContiguousBuffer()?;
                let (mut p, mut len) = (std::ptr::null_mut(), 0u32);
                buf.Lock(&mut p, None, Some(&mut len))?;
                let mut data = std::slice::from_raw_parts(p, len as usize).to_vec();
                buf.Unlock()?;
                if self.doubled && stream == AUDIO {
                    data = data.as_chunks::<8>().0.iter().flat_map(|c| c[..4].iter().copied()).collect();
                }
                return Ok(Some((data, ts as f64 / 1e7)));
            }
        }
    }

    /// The next picture, `None` at the end.
    pub fn next_picture(&mut self) -> Result<Option<Picture>> {
        loop {
            let before = self.shown;
            let next = self.next_given()?;
            if let Some(p) = next {
                // (Come back to.)
                if self.again > 0 && before.is_some_and(|b| p.time <= b + 1e-3) {
                    continue;
                }
                self.shown = Some(p.time);
                return Ok(Some(p));
            }
            // After a seek Windows' MPEG-1 and 2 decoder ends some ten pictures early now and then,
            // and some versions always keep the last H.264 picture of a transport stream.
            let h264 = self.video.as_ref().is_some_and(|v| v.codec == "h264");
            let frame = self.video.as_ref().and_then(|v| v.fps).map_or(0.04, |f| f.1 as f64 / f.0 as f64);
            let last = match &self.start {
                Some(s) if before.is_some() && h264 => s.video_last,
                Some(_) if before.is_some() => self.keys.last(&self.file, frame),
                _ => None,
            };
            let (video, audio) = self.mf_streams();
            match (before, last) {
                (Some(b), Some(l)) if b < l - frame / 2.0 && self.again < if h264 { 1 } else { 8 } && video && !audio => {
                    let again = self.again + 1;
                    let end = if h264 { crate::demux::es::end_of_stream(&self.file) } else { None };
                    if h264 && end.is_none() {
                        return Ok(None);
                    }
                    // (The same reader at the same place mostly ends early again.)
                    self.reader = Self::open_ended(&self.file, true, false, end.as_deref())?.reader;
                    self.seek_stream((b - again as f64).max(0.0), true, false)?;
                    (self.shown, self.again) = (before, again);
                }
                _ => return Ok(None),
            }
        }
    }

    fn next_given(&mut self) -> Result<Option<Picture>> {
        #[cfg(feature = "worker")]
        if let Some(p) = &mut self.soft {
            let pic = p.next()?;
            if self.video.as_ref() != Some(&p.info) {
                self.video = Some(p.info.clone());
            }
            return Ok(pic);
        }
        if self.video_done || self.video.is_none() {
            return Ok(None);
        }
        if let Some(p) = self.first_picture.take() {
            self.given = Some(p.time);
            return Ok(Some(p));
        }
        let planned = self.plan.is_some();
        let read = match if planned {
            self.next_planned()
        } else if let Some(p) = self.peeked.take() {
            Ok(p)
        } else {
            self.read(VIDEO)
        } {
            // Windows takes some formats it can't decode (H.264 with 10 bits or 4:4:4), and
            // only fails at the first picture.
            Err(e) if !self.pictured => {
                let codec = self.video.as_ref().map(|v| v.codec.clone()).unwrap_or_default();
                return Err(e.context(UndecodableVideo { codec }).context(self.name.clone()));
            }
            r => r?,
        };
        match read {
            Some((data, time)) => {
                self.pictured = true;
                let v = self.video.as_ref().ok_or_else(|| anyhow!("no picture stream"))?;
                let need = v.stride as usize * v.coded_height as usize * 3 / 2;
                if data.len() < need {
                    bail!("a picture of {} bytes, {} expected", data.len(), need);
                }
                if planned {
                    return Ok(Some(Picture { pixels: Pixels::Nv12(data), time }));
                }
                let time = self.in_row(time - self.video_shift)?;
                let time = self.on_time(time);
                if self.video_end.is_some_and(|end| time >= end - 1e-4) {
                    self.video_done = true;
                    return Ok(None);
                }
                Ok(Some(Picture { pixels: Pixels::Nv12(data), time }))
            }
            None => {
                self.video_done = true;
                Ok(None)
            }
        }
    }

    /// The next block of sound (interleaved f32) and its time, `None` at the end.
    pub fn next_sound(&mut self) -> Result<Option<(Vec<f32>, f64)>> {
        let own = if let Some(p) = &mut self.packet_sound {
            Some((p.next()?, &p.info))
        } else if let Some(s) = &mut self.stream_sound {
            Some((s.next()?, &s.info))
        } else {
            None
        };
        if let Some((s, info)) = own {
            if self.audio.as_ref() != Some(info) {
                self.audio = Some(info.clone());
            }
            return Ok(s);
        }
        // Asked for a stream the file doesn't have, Windows can search forever.
        if self.audio_done || self.audio.is_none() {
            return Ok(None);
        }
        if let Some(s) = self.first_sound.take() {
            return Ok(Some(s));
        }
        match self.read(AUDIO)? {
            Some((bytes, time)) => {
                let mut s = floats(&bytes);
                let ch = self.audio.as_ref().map_or(1, |a| a.channels.max(1) as usize);
                let rate = self.audio.as_ref().map_or(48000, |a| a.sample_rate) as f64;
                let mut t = time - self.audio_shift;
                if self.audio_skip > 0 {
                    let drop = (self.audio_skip as usize).min(s.len() / ch);
                    s.drain(..drop * ch);
                    self.audio_skip -= drop as u64;
                    t += drop as f64 / rate;
                    if s.is_empty() {
                        return self.next_sound();
                    }
                }
                if std::mem::take(&mut self.audio_landed) && let Some(left) = &mut self.audio_left {
                    *left = left.saturating_sub((t.max(0.0) * rate).round() as u64);
                }
                if let Some(left) = &mut self.audio_left {
                    let keep = (*left as usize).min(s.len() / ch);
                    s.truncate(keep * ch);
                    *left -= keep as u64;
                    if s.is_empty() {
                        self.audio_done = true;
                        return Ok(None);
                    }
                }
                Ok(Some((s, t)))
            }
            None => {
                self.audio_done = true;
                Ok(None)
            }
        }
    }
}

fn floats(b: &[u8]) -> Vec<f32> {
    b.as_chunks::<4>().0.iter().map(|c| f32::from_le_bytes(*c)).collect()
}

/// The sound decoders used for packets.
enum SoundDec {
    Mf(super::audio::MfAudioDecoder),
    Own(crate::decode::OwnSound),
    #[cfg(feature = "worker")]
    Opus(captare_codecs::opus::Decoder),
    PcmS16,
    PcmS16Be,
    PcmF32,
}

impl SoundDec {
    fn decode(&mut self, data: &[u8]) -> Result<Vec<f32>> {
        Ok(match self {
            SoundDec::Mf(d) => d.decode(data)?,
            SoundDec::Own(d) => d.decode(data)?,
            #[cfg(feature = "worker")]
            SoundDec::Opus(d) => d.decode(data)?,
            SoundDec::PcmS16 => data.as_chunks::<2>().0.iter().map(|c| i16::from_le_bytes(*c) as f32 / 32768.0).collect(),
            SoundDec::PcmS16Be => data.as_chunks::<2>().0.iter().map(|c| i16::from_be_bytes(*c) as f32 / 32768.0).collect(),
            SoundDec::PcmF32 => data.as_chunks::<4>().0.iter().map(|c| f32::from_le_bytes(*c)).collect(),
        })
    }

    fn flush(&mut self) -> Result<Vec<f32>> {
        Ok(match self {
            SoundDec::Mf(d) => d.flush()?,
            _ => Vec::new(),
        })
    }

    fn reset(&mut self) -> Result<()> {
        match self {
            SoundDec::Mf(d) => d.reset()?,
            SoundDec::Own(d) => d.flush(),
            #[cfg(feature = "worker")]
            SoundDec::Opus(d) => {
                d.reset();
                d.set_skip(0);
            }
            _ => {}
        }
        Ok(())
    }
}

/// Sound read by our demuxers (FFmpeg's packet times) and decoded packet by packet, trimmed
/// by [`AudioTrim`] as FFmpeg trims it.
struct PacketSound {
    demux: crate::demux::any::Demuxer,
    track: usize,
    dec: SoundDec,
    trim: crate::decode::AudioTrim,
    samples: crate::decode::PacketSamples,
    pending: std::collections::VecDeque<Vec<f32>>,
    ended: bool,
    /// Whether the decoder has given any sound yet.
    given: bool,
    info: AudioInfo,
    duration: Option<f64>,
}

impl PacketSound {
    /// `Ok(None)` when the file is not one our demuxers read or its sound is not decoded here.
    fn open(path: &std::path::Path) -> Result<Option<PacketSound>> {
        let Some(demux) = crate::demux::any::Demuxer::open(path)? else { return Ok(None) };
        let Some(track) = demux.tracks().iter().position(|t| matches!(t.kind, TrackKind::Audio { .. })) else { return Ok(None) };
        let t = demux.tracks()[track].clone();
        let TrackKind::Audio { .. } = t.kind else { return Ok(None) };
        // What FFmpeg's decoder gives: for HE-AAC the SBR rate, and two channels for one
        // with parametric stereo (found in the first packet when only the stream says so).
        let info = crate::decode::audio_output_probed(path, track)?;
        let (sample_rate, channels) = (info.sample_rate, info.channels);
        let dec = match t.codec {
            Codec::Other if crate::remux::codec_name(&t) == "pcm_s16be" => SoundDec::PcmS16Be,
            Codec::Mp3 | Codec::Vorbis => SoundDec::Mf(super::audio::MfAudioDecoder::new(t.codec, sample_rate, channels, &t.extradata)?),
            Codec::Other if crate::decode::is_mp2(&t) => SoundDec::Mf(super::audio::MfAudioDecoder::new(t.codec, sample_rate, channels, &[])?),
            #[cfg(feature = "worker")]
            Codec::Opus => SoundDec::Opus(captare_codecs::opus::Decoder::new(&t.extradata)?),
            Codec::PcmS16le => SoundDec::PcmS16,
            Codec::PcmF32le => SoundDec::PcmF32,
            _ => match crate::decode::OwnSound::new(&t)? {
                Some(d) => SoundDec::Own(d),
                None => return Ok(None),
            },
        };
        let trim = crate::decode::AudioTrim::new(sample_rate, channels, demux.start_padding(track), crate::decode::first_packets(&t), demux.is_matroska());
        let samples = crate::decode::PacketSamples::new(&t, demux.is_matroska());
        let duration = demux.duration();
        Ok(Some(PacketSound { demux, track, dec, trim, samples, pending: Default::default(), ended: false, given: false, info, duration }))
    }

    fn next(&mut self) -> Result<Option<(Vec<f32>, f64)>> {
        loop {
            if let Some(b) = self.pending.pop_front() {
                match self.trim.apply(b) {
                    Some(r) => return Ok(Some(r)),
                    None if self.trim.done() => return Ok(None),
                    None => continue,
                }
            }
            if self.ended || self.trim.done() {
                return Ok(None);
            }
            match self.demux.next()? {
                Some((pkt, discard)) => {
                    if pkt.track != self.track {
                        continue;
                    }
                    let tb = self.demux.tracks()[self.track].time_base;
                    let samples = self.samples.of(&pkt);
                    self.trim.on_packet(pkt.pts as f64 * tb.num as f64 / tb.den as f64, samples, discard);
                    let s = match self.dec.decode(&pkt.data) {
                        // FFmpeg goes on after a broken packet; what follows keeps its place.
                        Err(e) if matches!(self.dec, SoundDec::Mf(_)) && self.given => {
                            log::debug!("{}: {e:#}", self.info.codec);
                            vec![0.0; samples as usize * self.info.channels.max(1) as usize]
                        }
                        s => s?,
                    };
                    self.given |= !s.is_empty();
                    if !s.is_empty() {
                        if let SoundDec::Own(d) = &self.dec
                            && d.update(&mut self.info)
                        {
                            self.trim.reformat(self.info.sample_rate, self.info.channels);
                        }
                        self.pending.push_back(s);
                    }
                }
                None => {
                    self.ended = true;
                    let s = self.dec.flush()?;
                    if !s.is_empty() {
                        self.pending.push_back(s);
                    }
                }
            }
        }
    }

    fn seek(&mut self, secs: f64) -> Result<()> {
        if secs <= 0.0 { self.demux.rewind()? } else { self.demux.seek(secs)? }
        self.dec.reset()?;
        self.samples.reset();
        self.trim.restart(secs <= 0.0);
        self.pending.clear();
        self.ended = false;
        Ok(())
    }
}

/// The [`Plan`] of an MP4/MOV whose first video track has several edits.
fn plan(path: &std::path::Path) -> Option<Plan> {
    let Ok(Some(crate::demux::any::Demuxer::Mp4(d))) = crate::demux::any::Demuxer::open(path) else { return None };
    let i = d.tracks().iter().position(|t| t.is_video())?;
    let tb = d.tracks()[i].time_base;
    let secs = |t: i64| t as f64 * tb.num as f64 / tb.den as f64;
    let mut edits: Vec<Vec<(f64, f64)>> = d.edited(i).iter().map(|e| e.iter().map(|(stored, shown)| (secs(*stored), secs(*shown))).collect()).collect();
    edits.iter_mut().for_each(|e| e.sort_by(|a, b| a.0.total_cmp(&b.0)));
    (!edits.is_empty()).then_some(Plan { edits, at: (0, 0), jump: true })
}

/// What a track's edit list plays, in seconds.
#[derive(Debug, Default, Clone, Copy, PartialEq)]
struct Edit {
    /// Where the edit starts, in media time.
    start: f64,
    /// The empty edits before it: how late the track starts.
    delay: f64,
    /// How long it plays, when it is the last and the file says.
    len: Option<f64>,
}

/// Where an MP4/MOV's edit lists start each kind of track.
#[derive(Debug, Default, PartialEq)]
struct Edits {
    video: Edit,
    audio: Edit,
    /// Where the names of the file's `edts` boxes stand; none when no list moves anything.
    boxes: Vec<u64>,
}

/// Seconds to take off the picture times the file stores: FFmpeg starts with the first picture
/// at or after the edit's start (after its delay), which an edit between two pictures is not at.
fn video_shift(path: &std::path::Path, edit: Edit) -> f64 {
    if let Ok(Some(crate::demux::any::Demuxer::Mp4(d))) = crate::demux::any::Demuxer::open(path)
        && let Some(i) = d.tracks().iter().position(|t| t.is_video())
    {
        let tb = d.tracks()[i].time_base;
        return d.edit_shift(i) as f64 * tb.num as f64 / tb.den as f64;
    }
    edit.start - edit.delay
}

/// The first non-empty edit of the first video and first sound track of an MP4/MOV file,
/// as FFmpeg's mov demuxer applies it.
fn mp4_edits(path: &std::path::Path) -> Option<Edits> {
    use std::io::{Read, Seek, SeekFrom};
    let mut f = std::fs::File::open(path).ok()?;
    let len = f.metadata().ok()?.len();
    // Find moov at the top level.
    let mut pos = 0u64;
    let (moov_at, moov) = loop {
        if pos + 8 > len {
            return None;
        }
        f.seek(SeekFrom::Start(pos)).ok()?;
        let mut h = [0u8; 16];
        f.read_exact(&mut h[..8]).ok()?;
        let mut size = u32::from_be_bytes(h[..4].try_into().unwrap()) as u64;
        let mut head = 8;
        if size == 1 {
            f.read_exact(&mut h[8..16]).ok()?;
            size = u64::from_be_bytes(h[8..16].try_into().unwrap());
            head = 16;
        } else if size == 0 {
            size = len - pos;
        }
        if size < head {
            return None;
        }
        if &h[4..8] == b"moov" {
            if size > 64 << 20 {
                return None;
            }
            let mut b = vec![0u8; (size - head) as usize];
            f.read_exact(&mut b).ok()?;
            break (pos + head, b);
        }
        pos += size;
    };
    fn boxes(b: &[u8]) -> Vec<(&[u8], &[u8])> {
        let mut out = Vec::new();
        let mut i = 0;
        while i + 8 <= b.len() {
            let mut size = u32::from_be_bytes(b[i..i + 4].try_into().unwrap()) as usize;
            let kind = &b[i + 4..i + 8];
            let mut head = 8;
            if size == 1 && i + 16 <= b.len() {
                size = u64::from_be_bytes(b[i + 8..i + 16].try_into().unwrap()) as usize;
                head = 16;
            } else if size == 0 {
                size = b.len() - i;
            }
            if size < head || i + size > b.len() {
                break;
            }
            out.push((kind, &b[i + head..i + size]));
            i += size;
        }
        out
    }
    fn child<'a>(b: &'a [u8], k: &[u8]) -> Option<&'a [u8]> {
        boxes(b).into_iter().find(|(kind, _)| *kind == k).map(|(_, d)| d)
    }
    let movie_scale = child(&moov, b"mvhd").and_then(|m| {
        let at = if m.first() == Some(&1) { 20 } else { 12 };
        Some(u32::from_be_bytes(m.get(at..at + 4)?.try_into().ok()?))
    });
    let mut e = Edits::default();
    let (mut lists, mut moves) = (Vec::new(), false);
    let (mut got_v, mut got_a) = (false, false);
    for (kind, trak) in boxes(&moov) {
        if kind != b"trak" {
            continue;
        }
        lists.extend(boxes(trak).iter().filter(|(kind, _)| *kind == b"edts").map(|(kind, _)| moov_at + (kind.as_ptr() as usize - moov.as_ptr() as usize) as u64));
        let Some(mdia) = child(trak, b"mdia") else { continue };
        let Some(hdlr) = child(mdia, b"hdlr") else { continue };
        let Some(mdhd) = child(mdia, b"mdhd") else { continue };
        let handler = hdlr.get(8..12)?;
        let timescale = if mdhd.first() == Some(&1) { u32::from_be_bytes(mdhd.get(20..24)?.try_into().ok()?) } else { u32::from_be_bytes(mdhd.get(12..16)?.try_into().ok()?) };
        if timescale == 0 {
            continue;
        }
        let mut edit = Edit::default();
        if let Some(elst) = child(trak, b"edts").and_then(|edts| child(edts, b"elst")) {
            let v1 = elst.first() == Some(&1);
            let n = elst.get(4..8).map_or(0, |n| u32::from_be_bytes(n.try_into().unwrap()) as usize);
            // Durations are in the movie's time scale.
            let secs = |d: u64| movie_scale.filter(|m| *m > 0).map(|m| d as f64 / m as f64);
            for (i, entry) in elst.get(8..).unwrap_or_default().chunks_exact(if v1 { 20 } else { 12 }).take(n).enumerate() {
                let (d, t) = if v1 {
                    (u64::from_be_bytes(entry[..8].try_into().unwrap()), i64::from_be_bytes(entry[8..16].try_into().unwrap()))
                } else {
                    (u32::from_be_bytes(entry[..4].try_into().unwrap()) as u64, i32::from_be_bytes(entry[4..8].try_into().unwrap()) as i64)
                };
                if t < 0 {
                    edit.delay += secs(d).unwrap_or(0.0);
                    continue;
                }
                edit.start = t as f64 / timescale as f64;
                // Only the last edit says where the track ends.
                edit.len = if i + 1 == n && d > 0 { secs(d) } else { None };
                moves |= i + 1 < n;
                break;
            }
            moves |= edit.start > 0.0 || edit.delay > 0.0;
        }
        match handler {
            b"vide" if !got_v => {
                e.video = edit;
                got_v = true;
            }
            b"soun" if !got_a => {
                e.audio = edit;
                got_a = true;
            }
            _ => {}
        }
    }
    if moves {
        e.boxes = lists;
    }
    (got_v || got_a).then_some(e)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The packets of a file's first video or sound track from our demuxer: FFmpeg's times,
    /// and the contents (NAL units for H.264 and HEVC, which Windows gives with start codes).
    fn demuxed(path: &std::path::Path, video: bool) -> Vec<(f64, Vec<Vec<u8>>)> {
        let mut d = crate::demux::any::Demuxer::open_known(path).unwrap();
        let track = d.tracks().iter().position(|t| if video { t.is_video() } else { t.is_audio() }).unwrap();
        let t = d.tracks()[track].clone();
        // From avcC / hvcC.
        let nal = match t.codec {
            Codec::H264 => Some((t.extradata[4] & 3) as usize + 1),
            Codec::Hevc => Some((t.extradata[21] & 3) as usize + 1),
            _ => None,
        };
        let mut out = Vec::new();
        while let Some((p, _)) = d.next().unwrap() {
            if p.track == track {
                let parts = match nal {
                    // The start codes hide trailing zeros.
                    Some(n) => crate::types::length_nals(&p.data, n).into_iter().map(|n| n[..n.iter().rposition(|b| *b != 0).map_or(0, |e| e + 1)].to_vec()).collect(),
                    None => vec![p.data],
                };
                out.push((p.pts as f64 * t.time_base.num as f64 / t.time_base.den as f64, parts));
            }
        }
        out
    }

    fn fixed(t: impl Iterator<Item = f64>) -> String {
        t.take(12).map(|t| format!("{t:.4}")).collect::<Vec<_>>().join(" ")
    }

    /// The way to the last H.264 picture of a transport stream for the Windows versions that keep
    /// it: all the pictures, each once and at its time, also after a seek. (Here it isn't needed.)
    #[test]
    fn ended_streams_give_every_picture() {
        let Some(ff) = crate::filter::reftool::ffmpeg() else { return };
        for (name, bf) in [("a.ts", "0"), ("b.ts", "3"), ("c.m2ts", "2"), ("d.mts", "0")] {
            let f = ff.path(name);
            ff.run(&["-v", "error", "-f", "lavfi", "-i", "testsrc2=size=160x96:rate=25:duration=3", "-f", "lavfi", "-i", "sine=duration=3", "-pix_fmt", "yuv420p", "-c:v", "libx264", "-g", "25", "-bf", bf, "-c:a", "aac", &f]);
            let path = std::path::Path::new(&f);
            let all = |r: &mut Reader| {
                let mut v = Vec::new();
                while let Some(p) = r.next_given().unwrap() {
                    let Pixels::Nv12(d) = p.pixels else { panic!("{name}") };
                    v.push(((p.time * 1e4).round() as i64, d));
                }
                v
            };
            let mut r = Reader::open(path, true, false).unwrap();
            let want = all(&mut r);
            eprintln!("{name}: {} pictures", want.len());
            let end = crate::demux::es::end_of_stream(path).unwrap();
            r.reader = Reader::open_ended(path, true, false, Some(&end)).unwrap().reader;
            r.seek_stream(0.0, true, false).unwrap();
            let got = all(&mut r);
            assert_eq!(got.len(), 75, "{name}");
            // (A Windows that keeps the last one gives one fewer without the packet.)
            assert!(want.len() >= 74 && got[..want.len()] == want[..], "{name}: other pictures");
            r.reader = Reader::open_ended(path, true, false, Some(&end)).unwrap().reader;
            r.seek_stream(1.7, true, false).unwrap();
            let late = all(&mut r);
            assert!(late.len() >= 33 && got.ends_with(&late), "{name}: {} pictures after a seek", late.len());
        }
    }

    /// Without an edit list nothing is taken off: an MP4 without B-frames, one whose edit
    /// list starts at 0, and one with B-frames but no edit list (its first picture is late).
    #[test]
    fn files_without_an_edit_list_keep_their_times() {
        let Some(ff) = ffmpeg() else { return };
        let dir = tempfile::tempdir().unwrap();
        for (name, args, start) in [
            ("plain.mp4", vec!["-bf", "0", "-use_editlist", "0"], 0.0),
            ("zero.mp4", vec!["-bf", "0"], 0.0),
            ("late.mp4", vec!["-bf", "2", "-use_editlist", "0", "-avoid_negative_ts", "make_zero"], f64::NAN),
        ] {
            let f = dir.path().join(name);
            run(&ff, &[&["-f", "lavfi", "-i", "testsrc2=size=160x120:rate=30:duration=2", "-pix_fmt", "yuv420p", "-c:v", "libx264"], &args[..], &[f.to_str().unwrap()]].concat());
            let e = mp4_edits(&f).unwrap();
            assert!(e.video.start == 0.0 && e.video.delay == 0.0 && e.boxes.is_empty(), "{name}: {e:?}");
            let want = demuxed(&f, true).iter().map(|(t, _)| *t).fold(f64::MAX, f64::min);
            assert!(start.is_nan() || want == start, "{name}: {want}");
            let mut r = Reader::open(&f, true, false).unwrap();
            let (mut n, mut first) = (0, None);
            while let Some(p) = r.next_picture().unwrap() {
                first.get_or_insert(p.time);
                n += 1;
            }
            eprintln!("{name}: first picture {first:?}, FFmpeg's {want}");
            assert!(n == 60 && (first.unwrap() - want).abs() < 1e-3, "{name}: {n} pictures from {first:?}, FFmpeg's from {want}");
        }
    }

    /// Every Windows gives the same times, FFmpeg's once the edit list is taken off: for each
    /// packet FFmpeg has, Windows has the same one at that time, on every track. And the
    /// pictures come out at those times.
    #[test]
    fn edit_lists_are_applied_here() {
        let Some(ff) = ffmpeg() else { return };
        let dir = tempfile::tempdir().unwrap();
        let path = |n: &str| dir.path().join(n);
        let src = ["-f", "lavfi", "-i", "testsrc2=size=160x120:rate=30:duration=3", "-f", "lavfi", "-i", "sine=frequency=440:sample_rate=48000:duration=3", "-pix_fmt", "yuv420p"];
        let full = path("full.mp4");
        run(&ff, &[&src[..], &["-c:v", "libx264", "-g", "60", "-c:a", "aac", full.to_str().unwrap()]].concat());
        // Copies from inside a GOP: the edit starts long after the first packet.
        for (name, at) in [("cut.mp4", "1.3"), ("cut.mov", "0.51")] {
            run(&ff, &["-ss", at, "-i", full.to_str().unwrap(), "-c", "copy", path(name).to_str().unwrap()]);
        }
        run(&ff, &["-ss", "1.3", "-i", full.to_str().unwrap(), "-c", "copy", "-movflags", "frag_keyframe+delay_moov", path("fragments.mp4").to_str().unwrap()]);
        run(&ff, &[&src[..], &["-c:v", "libx265", "-x265-params", "log-level=error", "-tag:v", "hvc1", "-c:a", "aac", path("hevc.mp4").to_str().unwrap()]].concat());
        // The pictures start late: an empty edit before the real one.
        run(&ff, &["-i", full.to_str().unwrap(), "-itsoffset", "0.7", "-i", full.to_str().unwrap(), "-map", "0:a", "-map", "1:v", "-c", "copy", path("late.mp4").to_str().unwrap()]);
        for name in ["full.mp4", "cut.mp4", "cut.mov", "fragments.mp4", "hevc.mp4", "late.mp4"] {
            let f = path(name);
            let e = mp4_edits(&f).unwrap();
            assert!(!e.boxes.is_empty(), "{name}: {e:?}");
            assert_eq!(name == "late.mp4", e.video.delay > 0.6, "{name}: {e:?}");
            for (stream, edit) in [(VIDEO, e.video), (AUDIO, e.audio)] {
                let ours = demuxed(&f, stream == VIDEO);
                // A reader with nothing set up gives the file's packets.
                let mut r = Reader::open_mf(&f, false, false).unwrap();
                // SAFETY: valid reader.
                unsafe { r.mf().unwrap().SetStreamSelection(stream, true).unwrap() };
                let mut windows = Vec::new();
                while let Some((data, at)) = r.read(stream).unwrap() {
                    windows.push((at - if stream == VIDEO { r.video_shift } else { edit.start - edit.delay }, data));
                }
                let times = format!("{name}, stream {stream:#x}, {edit:?}\n  Windows {} packets: {}\n  FFmpeg {} packets: {}", windows.len(), fixed(windows.iter().map(|w| w.0)), ours.len(), fixed(ours.iter().map(|o| o.0)));
                eprintln!("{times}");
                for (t, parts) in &ours {
                    // Windows rounds to 100 ns, the file to its time base. It may put the
                    // parameter sets in front of the packet's own NAL units.
                    let same = |data: &[u8]| if parts.len() == 1 && parts[0] == data { true } else { crate::types::annexb_nals(data).iter().map(|n| n.to_vec()).collect::<Vec<_>>().ends_with(parts) };
                    let there = windows.iter().find(|(at, _)| (at - t).abs() < 1e-3);
                    assert!(there.is_some_and(|(_, d)| same(d)), "no such packet at {t:.4}: {times}");
                }
            }
            // Without the worker's decoders HEVC needs the Store's extension.
            if name == "hevc.mp4" && cfg!(not(feature = "worker")) && Reader::open(&f, true, false).is_err() {
                continue;
            }
            let mut want: Vec<f64> = demuxed(&f, true).iter().map(|(t, _)| *t).filter(|t| *t >= -1e-6).collect();
            want.sort_by(f64::total_cmp);
            let mut r = Reader::open(&f, true, true).unwrap();
            let mut got = Vec::new();
            while let Some(p) = r.next_picture().unwrap() {
                if p.time >= -1e-3 {
                    got.push(p.time);
                }
            }
            let times = format!("{name}: {} pictures at {}, FFmpeg {} at {}", got.len(), fixed(got.iter().copied()), want.len(), fixed(want.iter().copied()));
            eprintln!("{times}");
            assert!(got.len() == want.len() && got.iter().zip(&want).all(|(a, b)| (a - b).abs() < 1e-3), "{times}");
        }
    }

    /// MP3 starts and ends where FFmpeg has it: the decoder's delay, the encoder's padding and
    /// the frame that describes a bare file.
    #[test]
    fn mp3_is_where_ffmpeg_has_it() {
        let Some(ff) = ffmpeg() else { return };
        let dir = tempfile::tempdir().unwrap();
        for (name, args) in [
            ("a.mkv", &["-ac", "2"][..]),
            ("b.mp4", &["-ac", "1"]),
            ("c.mp3", &["-ac", "2"]),
            ("d.mp3", &["-ac", "1", "-ar", "22050", "-id3v2_version", "3", "-metadata", "title=A"]),
            ("e.mp3", &["-ac", "1", "-write_xing", "0"]),
        ] {
            let f = dir.path().join(name);
            run(&ff, &[&["-f", "lavfi", "-i", "aevalsrc=0.4*sin(2*PI*(300*t+200*t*t)):s=48000:d=3", "-c:a", "libmp3lame", "-b:a", "128k"][..], args, &[f.to_str().unwrap()]].concat());
            let raw = dir.path().join(format!("{name}.f32"));
            run(&ff, &["-i", f.to_str().unwrap(), "-f", "f32le", raw.to_str().unwrap()]);
            let want = floats(&std::fs::read(&raw).unwrap());
            let mut r = Reader::open(&f, false, true).unwrap();
            let (mut got, mut first) = (Vec::new(), None);
            while let Some((s, t)) = r.next_sound().unwrap() {
                first.get_or_insert(t);
                got.extend(s);
            }
            let info = r.audio.clone().unwrap();
            let first = first.unwrap() * info.sample_rate as f64;
            assert!(first.abs() < 2.0, "{name}: from sample {first}");
            assert_eq!(got.len(), want.len(), "{name}");
            let (e, all) = got.iter().zip(&want).fold((0.0f64, 0.0f64), |(e, p), (a, b)| (e + (a - b).powi(2) as f64, p + b.powi(2) as f64));
            assert!(10.0 * (all / e).log10() > 70.0, "{name}: other sound");
        }
    }

    #[test]
    fn verbatim_paths_are_made_plain() {
        for (a, b) in [(r"\\?\C:\v\a b.mp4", r"C:\v\a b.mp4"), (r"\\?\UNC\host\share\a.mp4", r"\\host\share\a.mp4"), (r"C:\v\a.mp4", r"C:\v\a.mp4"), (r"\\?\Volume{x}\a.mp4", r"\\?\Volume{x}\a.mp4")] {
            assert_eq!(plain_path(std::path::Path::new(a)), std::path::Path::new(b));
        }
    }
    use crate::mux::wav::test_ffmpeg::{ffmpeg, run};

    fn count(path: &std::path::Path) -> (Reader, usize, usize, f64, f64) {
        let mut r = Reader::open(path, true, true).unwrap();
        let (mut pics, mut first, mut last) = (0, f64::MAX, 0.0f64);
        while let Some(p) = r.next_picture().unwrap() {
            pics += 1;
            first = first.min(p.time);
            last = last.max(p.time);
        }
        let mut samples = 0;
        while let Some((s, _)) = r.next_sound().unwrap() {
            samples += s.len();
        }
        (r, pics, samples, first, last)
    }

    /// Files made by the reference FFmpeg decode with the right sizes, frame counts, sound
    /// length and timing.
    #[test]
    fn decodes_ffmpeg_files() {
        let Some(ff) = ffmpeg() else { return };
        let dir = tempfile::tempdir().unwrap();
        let cases = [
            ("h264.mp4", vec!["-c:v", "libx264", "-pix_fmt", "yuv420p", "-c:a", "aac"], 320, 240, "H264"),
            ("odd.mp4", vec!["-c:v", "libx264", "-pix_fmt", "yuv420p", "-c:a", "aac"], 172, 96, "H264"),
            ("h264.mkv", vec!["-c:v", "libx264", "-pix_fmt", "yuv420p", "-c:a", "libopus"], 320, 240, "H264"),
            ("vp9.webm", vec!["-c:v", "libvpx-vp9", "-deadline", "realtime", "-cpu-used", "8", "-c:a", "libopus"], 320, 240, "VP90"),
        ];
        for (name, codec, w, h, fourcc) in cases {
            let out = dir.path().join(name);
            let mut a: Vec<String> = ["-f", "lavfi", "-i", &format!("testsrc2=size={}x{}:rate=30:duration=2", w | (name == "odd.mp4") as u32, h | (name == "odd.mp4") as u32), "-f", "lavfi", "-i", "sine=frequency=440:sample_rate=48000:duration=2", "-ac", "2"]
                .iter()
                .map(|s| s.to_string())
                .collect();
            a.extend(codec.iter().map(|s| s.to_string()));
            a.push("-shortest".into());
            a.push(out.to_string_lossy().into_owned());
            run(&ff, &a);
            let (r, pics, samples, first, last) = count(&out);
            let v = r.video.clone().unwrap();
            let au = r.audio.clone().unwrap();
            eprintln!("{name}: {v:?} {au:?} {pics} pictures {first:.3}-{last:.3}s, {samples} samples, duration {:?}", r.duration);
            assert_eq!((v.width, v.height), (w, h), "{name} size");
            assert_eq!(v.codec, crate::decode::codec_name(fourcc));
            assert_eq!(pics, 60, "{name} pictures");
            assert!(first.abs() < 0.001 && (last - 59.0 / 30.0).abs() < 0.002, "{name} times {first} {last}");
            assert_eq!((au.sample_rate, au.channels), (48000, 2));
            // Priming and padding come off as FFmpeg takes them off: exactly 2 s in MP4.
            let n = samples / 2;
            if name.ends_with(".mp4") {
                assert_eq!(n, 96000, "{name} sound samples");
            } else {
                assert!((n as f64 / 48000.0 - 2.0).abs() < 0.03, "{name}: {n} samples");
            }
            assert!(r.duration.is_some_and(|d| (d - 2.0).abs() < 0.05), "{name} duration");
        }
    }

    #[test]
    fn seeks_to_a_keyframe_before_the_time() {
        let Some(ff) = ffmpeg() else { return };
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("s.mp4");
        run(&ff, &["-f", "lavfi", "-i", "testsrc2=size=160x120:rate=30:duration=6", "-c:v", "libx264", "-g", "30", "-pix_fmt", "yuv420p", out.to_str().unwrap()]);
        let mut r = Reader::open(&out, true, false).unwrap();
        r.seek(3.5).unwrap();
        let p = r.next_picture().unwrap().unwrap();
        assert!(p.time <= 3.5 + 1e-6 && p.time > 2.5, "landed at {}", p.time);
        let mut n = 1;
        while r.next_picture().unwrap().is_some() {
            n += 1;
        }
        assert_eq!(n as f64, ((6.0 - p.time) * 30.0).round());
    }

    #[test]
    fn missing_and_bad_files_are_errors() {
        assert!(Reader::open(std::path::Path::new("no such file.mp4"), true, true).is_err());
        let dir = tempfile::tempdir().unwrap();
        let bad = dir.path().join("bad.mp4");
        std::fs::write(&bad, b"not a video at all").unwrap();
        assert!(Reader::open(&bad, true, true).is_err());
    }

    /// The sound matches FFmpeg's own decode sample for sample: same count, no shift.
    #[test]
    fn sound_lines_up_with_ffmpeg() {
        let Some(ff) = ffmpeg() else { return };
        let dir = tempfile::tempdir().unwrap();
        for (name, codec) in [("n.mp4", "aac"), ("a.mkv", "aac"), ("n.mkv", "libopus"), ("n.webm", "libopus")] {
            let f = dir.path().join(name);
            let raw = dir.path().join(format!("{name}.f32"));
            run(&ff, &["-f", "lavfi", "-i", "anoisesrc=d=2:c=pink:r=48000:a=0.3", "-ac", "2", "-c:a", codec, f.to_str().unwrap()]);
            run(&ff, &["-i", f.to_str().unwrap(), "-f", "f32le", raw.to_str().unwrap()]);
            let want: Vec<f32> = std::fs::read(&raw).unwrap().as_chunks::<4>().0.iter().map(|b| f32::from_le_bytes(*b)).collect();
            let mut r = Reader::open(&f, false, true).unwrap();
            let mut got = Vec::new();
            let mut first = None;
            while let Some((s, t)) = r.next_sound().unwrap() {
                first.get_or_insert(t);
                got.extend(s);
            }
            let mse = want.iter().zip(&got).skip(4000).take(40000).map(|(a, b)| ((a - b) as f64).powi(2)).sum::<f64>() / 40000.0;
            eprintln!("{name}: ffmpeg {} samples, ours {}, first at {first:?}, mse {mse:e}", want.len() / 2, got.len() / 2);
            assert_eq!(got.len(), want.len(), "{name} sample count");
            assert!(mse < 1e-8, "{name} sound differs or is shifted (mse {mse})");
        }
    }
}
