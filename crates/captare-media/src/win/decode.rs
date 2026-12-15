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
pub use crate::decode::{AudioInfo, Nv12Picture, VideoInfo};

const VIDEO: u32 = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;
const AUDIO: u32 = MF_SOURCE_READER_FIRST_AUDIO_STREAM.0 as u32;
const SOURCE: u32 = MF_SOURCE_READER_MEDIASOURCE.0 as u32;

pub struct Reader {
    reader: Option<IMFSourceReader>,
    pub video: Option<VideoInfo>,
    pub audio: Option<AudioInfo>,
    /// Seconds, when known.
    pub duration: Option<f64>,
    video_done: bool,
    audio_done: bool,
    /// Seconds to take off every picture time: an MP4 edit list's start, which FFmpeg applies
    /// and Media Foundation applies on some Windows versions only (see `measure`).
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
    audio_len: Option<f64>,
    /// Sound from our own demuxer and decoders (MP4/MKV/WebM), trimmed as FFmpeg trims it.
    packet_sound: Option<PacketSound>,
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
        let mf_audio = audio && packet_sound.is_none();
        let mut r = if !video && !mf_audio {
            // Only packet sound: no Media Foundation reader needed for pictures.
            match Self::open_mf(path, false, false) {
                Ok(r) => r,
                Err(_) => Reader { reader: None, video: None, audio: None, duration: None, video_done: true, audio_done: true, video_shift: 0.0, audio_shift: 0.0, audio_lead: 0.0, audio_skip: 0, video_end: None, audio_left: None, audio_len: None, packet_sound: None },
            }
        } else {
            match Self::open_mf(path, video, mf_audio) {
                Ok(r) => r,
                Err(e) if packet_sound.is_none() => return Err(e),
                Err(_) => Reader { reader: None, video: None, audio: None, duration: None, video_done: true, audio_done: true, video_shift: 0.0, audio_shift: 0.0, audio_lead: 0.0, audio_skip: 0, video_end: None, audio_left: None, audio_len: None, packet_sound: None },
            }
        };
        if let Some(p) = packet_sound {
            r.audio = Some(p.info.clone());
            r.duration = r.duration.or(p.duration);
            r.packet_sound = Some(p);
        }
        if r.video.is_none() && r.audio.is_none() {
            bail!("{} has nothing Windows can decode", path.display());
        }
        Ok(r)
    }

    fn open_mf(path: &std::path::Path, video: bool, audio: bool) -> Result<Reader> {
        let abs = plain_path(&std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf()));
        // SAFETY: Media Foundation calls with valid arguments; every result is checked.
        unsafe {
            match Self::open_with(path, &abs, video, audio, false) {
                Ok(r) if !video || r.video.is_some() => return Ok(r),
                Ok(_) | Err(_) => {}
            }
            // The decoder gives no NV12 by itself: let the reader's video processor convert.
            Self::open_with(path, &abs, video, audio, true)
        }
    }

    unsafe fn open_with(path: &std::path::Path, abs: &std::path::Path, video: bool, audio: bool, processing: bool) -> Result<Reader> {
        // SAFETY: Media Foundation calls with valid arguments; every result is checked.
        unsafe {
            let mut attrs = None;
            MFCreateAttributes(&mut attrs, 2)?;
            let attrs = attrs.ok_or_else(|| anyhow!("no attributes"))?;
            if processing {
                attrs.SetUINT32(&MF_SOURCE_READER_ENABLE_ADVANCED_VIDEO_PROCESSING, 1)?;
            }
            let reader = MFCreateSourceReaderFromURL(&HSTRING::from(abs.as_os_str()), &attrs).with_context(|| format!("Windows cannot open {}", path.display()))?;
            reader.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false)?;
            let mut r = Reader { reader: Some(reader), video: None, audio: None, duration: None, video_done: !video, audio_done: !audio, video_shift: 0.0, audio_shift: 0.0, audio_lead: 0.0, audio_skip: 0, video_end: None, audio_left: None, audio_len: None, packet_sound: None };
            // Before the decoders are set up, while the reader still gives the file's packets.
            let edits = mp4_edits(abs).map(|e| {
                let v = if video { r.measure(abs, VIDEO, e.video) } else { Measured { shift: e.video, lead: e.video } };
                let a = if audio { r.measure(abs, AUDIO, e.audio) } else { Measured { shift: e.audio, lead: e.audio } };
                (e, v, a)
            });
            if video && r.mf()?.SetStreamSelection(VIDEO, true).is_ok() {
                r.video = r.setup_video().map_err(|e| log::debug!("no pictures from {}: {e:#}", path.display())).ok();
                if r.video.is_none() {
                    let _ = r.mf()?.SetStreamSelection(VIDEO, false);
                    r.video_done = true;
                }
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
            if let Some((e, v, a)) = edits {
                r.video_shift = v.shift;
                r.audio_shift = a.shift;
                r.audio_lead = a.lead;
                r.video_end = e.video_len;
                r.audio_len = e.audio_len;
                if let Some(a) = &r.audio {
                    r.audio_skip = (r.audio_lead * a.sample_rate as f64).round() as u64;
                    r.audio_left = e.audio_len.map(|l| (l * a.sample_rate as f64).round() as u64);
                }
            }
            if (video || audio) && r.video.is_none() && r.audio.is_none() {
                bail!("{} has nothing Windows can decode", path.display());
            }
            Ok(r)
        }
    }

    /// How far Windows' times on `stream` are ahead of FFmpeg's, for a track whose edit list
    /// starts at `listed`. Some Windows versions apply MP4 edit lists and some don't (with the
    /// same DLL version), so it is found out from the packets: see [`Reader::try_measure`].
    /// `listed` when they don't tell.
    fn measure(&mut self, path: &std::path::Path, stream: u32, listed: f64) -> Measured {
        if listed > 0.0 {
            match self.try_measure(path, stream, listed) {
                Ok(Some(m)) => {
                    log::debug!("{}: the edit list starts at {listed:.4} s; Windows' times are {:.4} s ahead", path.display(), m.shift);
                    return m;
                }
                Ok(None) => log::debug!("{}: the packets don't tell whether Windows applies the edit list", path.display()),
                Err(e) => log::debug!("{}: Windows' times could not be checked: {e:#}", path.display()),
            }
        }
        Measured { shift: listed, lead: listed }
    }

    /// Compare Windows' packets with our demuxer's (which have FFmpeg's times), were the edit
    /// list applied or not: at each of Windows' times we must have the same packet. `None` when
    /// that rules out neither (or both): all packets alike, as in silence.
    fn try_measure(&mut self, path: &std::path::Path, stream: u32, listed: f64) -> Result<Option<Measured>> {
        let Some(mut ours) = Packets::open(path, stream == VIDEO)? else { return Ok(None) };
        // SAFETY: valid reader; only this stream is read, then the reader is put back.
        unsafe { self.mf()?.SetStreamSelection(stream, true)? };
        let found = ours.compare(listed, || self.read(stream));
        // SAFETY: as above. (A reader with no stream selected refuses to seek.)
        unsafe {
            self.mf()?.SetCurrentPosition(&GUID::zeroed(), &PROPVARIANT::from(0i64))?;
            self.mf()?.SetStreamSelection(stream, false)?;
        }
        found
    }

    unsafe fn setup_video(&mut self) -> Result<VideoInfo> {
        // SAFETY: valid reader; media types made here.
        unsafe {
            let native = self.mf()?.GetNativeMediaType(VIDEO, 0)?;
            let codec = crate::decode::codec_name(&fourcc_name(&native.GetGUID(&MF_MT_SUBTYPE)?));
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
            let t = MFCreateMediaType()?;
            t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
            t.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_Float)?;
            self.mf()?.SetCurrentMediaType(AUDIO, None, &t).context("no float sound")?;
            let cur = self.mf()?.GetCurrentMediaType(AUDIO)?;
            Ok(AudioInfo { sample_rate: cur.GetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND)?, channels: cur.GetUINT32(&MF_MT_AUDIO_NUM_CHANNELS)? as u16, channel_mask: 0, codec })
        }
    }

    /// Go to `secs`: the reader lands on the keyframe before it; [`Reader::next_picture`] and
    /// [`Reader::next_sound`] then give what comes from there (callers drop what is before
    /// `secs`, as FFmpeg's accurate seeking does).
    pub fn seek(&mut self, secs: f64) -> Result<()> {
        if let Some(p) = &mut self.packet_sound {
            p.seek(secs)?;
            // Windows' reader has nothing else to read (it may have no stream selected,
            // and then refuses to seek).
            if self.reader.is_none() || self.video.is_none() {
                return Ok(());
            }
        }
        let shift = if self.video.is_some() { self.video_shift } else { self.audio_shift };
        let media = if secs <= 0.0 { 0.0 } else { secs + shift };
        if secs <= 0.0 {
            self.audio_skip = self.audio.as_ref().map_or(0, |a| (self.audio_lead * a.sample_rate as f64).round() as u64);
        } else {
            self.audio_skip = 0;
        }
        let rate = self.audio.as_ref().map_or(0.0, |a| a.sample_rate as f64);
        self.audio_left = self.audio_len.map(|l| ((l - secs.max(0.0)).max(0.0) * rate).round() as u64);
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
        self.video_done = self.video.is_none();
        self.audio_done = self.audio.is_none() || self.packet_sound.is_some();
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
            let Some(sample) = sample else { continue };
            // SAFETY: the sample's buffer is locked while copied.
            unsafe {
                let buf = sample.ConvertToContiguousBuffer()?;
                let (mut p, mut len) = (std::ptr::null_mut(), 0u32);
                buf.Lock(&mut p, None, Some(&mut len))?;
                let data = std::slice::from_raw_parts(p, len as usize).to_vec();
                buf.Unlock()?;
                return Ok(Some((data, ts as f64 / 1e7)));
            }
        }
    }

    /// The next picture, `None` at the end.
    pub fn next_picture(&mut self) -> Result<Option<Nv12Picture>> {
        if self.video_done {
            return Ok(None);
        }
        match self.read(VIDEO)? {
            Some((data, time)) => {
                let v = self.video.as_ref().ok_or_else(|| anyhow!("no picture stream"))?;
                let need = v.stride as usize * v.coded_height as usize * 3 / 2;
                if data.len() < need {
                    bail!("a picture of {} bytes, {} expected", data.len(), need);
                }
                let time = time - self.video_shift;
                if self.video_end.is_some_and(|end| time >= end - 1e-4) {
                    self.video_done = true;
                    return Ok(None);
                }
                Ok(Some(Nv12Picture { data, time }))
            }
            None => {
                self.video_done = true;
                Ok(None)
            }
        }
    }

    /// The next block of sound (interleaved f32) and its time, `None` at the end.
    pub fn next_sound(&mut self) -> Result<Option<(Vec<f32>, f64)>> {
        if let Some(p) = &mut self.packet_sound {
            return p.next();
        }
        if self.audio_done {
            return Ok(None);
        }
        match self.read(AUDIO)? {
            Some((bytes, time)) => {
                let mut s: Vec<f32> = bytes.as_chunks::<4>().0.iter().map(|b| f32::from_le_bytes(*b)).collect();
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

/// The sound decoders used for packets.
enum SoundDec {
    Mf(super::audio::MfAudioDecoder),
    Aac(Box<crate::audio::aac::dec::AacDecoder>),
    #[cfg(feature = "worker")]
    Opus(captare_codecs::opus::Decoder),
    PcmS16,
    PcmF32,
}

impl SoundDec {
    fn decode(&mut self, data: &[u8]) -> Result<Vec<f32>> {
        Ok(match self {
            SoundDec::Mf(d) => d.decode(data)?,
            SoundDec::Aac(d) => d.decode(data)?,
            #[cfg(feature = "worker")]
            SoundDec::Opus(d) => d.decode(data)?,
            SoundDec::PcmS16 => data.as_chunks::<2>().0.iter().map(|c| i16::from_le_bytes(*c) as f32 / 32768.0).collect(),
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
            SoundDec::Aac(d) => d.flush(),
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
    pending: std::collections::VecDeque<Vec<f32>>,
    ended: bool,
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
        let (sample_rate, channels, channel_mask) = crate::decode::audio_output_probed(path, track)?;
        let dec = match t.codec {
            Codec::Aac => SoundDec::Aac(Box::new(crate::decode::aac_decoder(&t)?)),
            Codec::Mp3 => SoundDec::Mf(super::audio::MfAudioDecoder::new(t.codec, sample_rate, channels, &t.extradata)?),
            #[cfg(feature = "worker")]
            Codec::Opus => SoundDec::Opus(captare_codecs::opus::Decoder::new(&t.extradata)?),
            Codec::PcmS16le => SoundDec::PcmS16,
            Codec::PcmF32le => SoundDec::PcmF32,
            _ => return Ok(None),
        };
        let trim = crate::decode::AudioTrim::new(sample_rate, channels, demux.start_padding(track), 0, demux.is_matroska());
        let duration = demux.duration();
        Ok(Some(PacketSound { demux, track, dec, trim, pending: Default::default(), ended: false, info: AudioInfo { sample_rate, channels, channel_mask, codec: t.codec.name().to_string() }, duration }))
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
                    let t = &self.demux.tracks()[self.track];
                    let tb = t.time_base;
                    self.trim.on_packet(pkt.pts as f64 * tb.num as f64 / tb.den as f64, crate::decode::packet_samples(t, &pkt, self.demux.is_matroska()), discard);
                    let s = self.dec.decode(&pkt.data)?;
                    if !s.is_empty() {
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
        self.demux.seek(secs)?;
        self.dec.reset()?;
        self.trim.restart(secs <= 0.0);
        self.pending.clear();
        self.ended = false;
        Ok(())
    }
}

/// Where an MP4/MOV's edit lists start each kind of track, in seconds of media time.
/// Windows' times on one track against FFmpeg's.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Measured {
    /// Seconds to take off Windows' times.
    shift: f64,
    /// Seconds of the track before 0, read from the start.
    lead: f64,
}

impl Measured {
    /// Windows' first packet is at `first`, and its times are `shift` ahead.
    fn new(first: f64, shift: f64) -> Measured {
        Measured { shift, lead: (shift - first).max(0.0) }
    }
}

/// The packets of a file's first video or sound track from our demuxer, with FFmpeg's times.
struct Packets {
    demuxer: crate::demux::any::Demuxer,
    track: usize,
    time_base: f64,
    /// Bytes of a NAL length (H.264 and HEVC: Windows gives start codes in their place).
    nal_length: Option<usize>,
    /// Read so far: time and contents, and the last decoding time.
    read: Vec<(f64, Vec<u8>)>,
    dts: f64,
}

impl Packets {
    fn open(path: &std::path::Path, video: bool) -> Result<Option<Packets>> {
        let Some(demuxer) = crate::demux::any::Demuxer::open(path)? else { return Ok(None) };
        let Some(track) = demuxer.tracks().iter().position(|t| if video { matches!(t.kind, TrackKind::Video { .. }) } else { matches!(t.kind, TrackKind::Audio { .. }) }) else { return Ok(None) };
        let t = &demuxer.tracks()[track];
        let time_base = t.time_base.num as f64 / t.time_base.den as f64;
        // From avcC / hvcC.
        let nal_length = match t.codec {
            Codec::H264 => t.extradata.get(4).map(|b| (b & 3) as usize + 1),
            Codec::Hevc => t.extradata.get(21).map(|b| (b & 3) as usize + 1),
            _ => None,
        };
        Ok(Some(Packets { demuxer, track, time_base, nal_length, read: Vec::new(), dts: f64::MIN }))
    }

    /// Which of the two times `windows` gives its packets (contents and time, `None` at the
    /// end): FFmpeg's, or `listed` ahead of them.
    fn compare(&mut self, listed: f64, mut windows: impl FnMut() -> Result<Option<(Vec<u8>, f64)>>) -> Result<Option<Measured>> {
        let shifts = [0.0, listed];
        let (mut same, mut different) = ([false; 2], [false; 2]);
        let mut first = None;
        // The sound packets before a late edit aren't in our demuxer's output: read past them.
        for _ in 0..5000 {
            let Some((data, at)) = windows()? else { break };
            let first = *first.get_or_insert(at);
            for (i, shift) in shifts.iter().enumerate() {
                match self.same_at(&data, at - shift)? {
                    Some(true) => same[i] = true,
                    Some(false) => different[i] = true,
                    None => {}
                }
            }
            match (different, same) {
                ([true, true], _) => return Ok(None),
                ([false, true], [true, _]) => return Ok(Some(Measured::new(first, shifts[0]))),
                ([true, false], [_, true]) => return Ok(Some(Measured::new(first, shifts[1]))),
                _ => {}
            }
        }
        Ok(None)
    }

    /// Whether our packet at `time` is Windows' `data` (not when we have none at that time);
    /// `None` before our first packet and after our last.
    fn same_at(&mut self, data: &[u8], time: f64) -> Result<Option<bool>> {
        // A packet is never shown before it is decoded: none at `time` comes after this.
        while self.dts <= time + 1e-3 {
            let Some((p, _)) = self.demuxer.next()? else {
                self.dts = f64::MAX;
                break;
            };
            if p.track == self.track {
                self.dts = p.dts as f64 * self.time_base;
                self.read.push((p.pts as f64 * self.time_base, p.data));
            }
        }
        // Windows rounds to 100 ns, the file to its time base.
        let Some((_, ours)) = self.read.iter().find(|(t, _)| (t - time).abs() < 1e-3) else {
            let within = self.read.iter().any(|(t, _)| *t < time) && self.read.iter().any(|(t, _)| *t > time);
            return Ok(within.then_some(false));
        };
        let Some(n) = self.nal_length else { return Ok(Some(ours == data)) };
        let theirs = crate::types::annexb_nals(data);
        let ours: Vec<&[u8]> = crate::types::length_nals(ours, n).into_iter().map(|n| &n[..n.iter().rposition(|b| *b != 0).map_or(0, |e| e + 1)]).collect();
        // Windows may put the parameter sets in front of the packet's own NAL units.
        Ok(Some(!ours.is_empty() && theirs.ends_with(&ours)))
    }
}

#[derive(Debug, Default, PartialEq)]
struct Edits {
    video: f64,
    audio: f64,
    /// How long the edit plays, in seconds, when the file says.
    video_len: Option<f64>,
    audio_len: Option<f64>,
}

/// The first non-empty edit of the first video and first sound track of an MP4/MOV file,
/// as FFmpeg's mov demuxer applies it (an empty first edit, a delay, is ignored here as
/// Media Foundation already starts such tracks late).
fn mp4_edits(path: &std::path::Path) -> Option<Edits> {
    use std::io::{Read, Seek, SeekFrom};
    let mut f = std::fs::File::open(path).ok()?;
    let len = f.metadata().ok()?.len();
    // Find moov at the top level.
    let mut pos = 0u64;
    let moov = loop {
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
            break b;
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
    let child = |b: &'_ [u8], k: &[u8]| -> Option<Vec<u8>> { boxes(b).into_iter().find(|(kind, _)| *kind == k).map(|(_, d)| d.to_vec()) };
    let movie_scale = child(&moov, b"mvhd").and_then(|m| {
        let at = if m.first() == Some(&1) { 20 } else { 12 };
        Some(u32::from_be_bytes(m.get(at..at + 4)?.try_into().ok()?))
    });
    let mut e = Edits::default();
    let (mut got_v, mut got_a) = (false, false);
    for (kind, trak) in boxes(&moov) {
        if kind != b"trak" {
            continue;
        }
        let Some(mdia) = child(trak, b"mdia") else { continue };
        let Some(hdlr) = child(&mdia, b"hdlr") else { continue };
        let Some(mdhd) = child(&mdia, b"mdhd") else { continue };
        let handler = hdlr.get(8..12)?;
        let timescale = if mdhd.first() == Some(&1) { u32::from_be_bytes(mdhd.get(20..24)?.try_into().ok()?) } else { u32::from_be_bytes(mdhd.get(12..16)?.try_into().ok()?) };
        if timescale == 0 {
            continue;
        }
        let start = child(trak, b"edts").and_then(|edts| child(&edts, b"elst")).and_then(|elst| {
            let v1 = elst.first() == Some(&1);
            let n = u32::from_be_bytes(elst.get(4..8)?.try_into().ok()?) as usize;
            let w = if v1 { 20 } else { 12 };
            (0..n).find_map(|i| {
                let o = 8 + i * w;
                let (d, t) = if v1 {
                    (u64::from_be_bytes(elst.get(o..o + 8)?.try_into().ok()?), i64::from_be_bytes(elst.get(o + 8..o + 16)?.try_into().ok()?))
                } else {
                    (u32::from_be_bytes(elst.get(o..o + 4)?.try_into().ok()?) as u64, i32::from_be_bytes(elst.get(o + 4..o + 8)?.try_into().ok()?) as i64)
                };
                // Only a single real edit says where the track ends.
                (t >= 0).then_some((t, (n == 1 || (n == 2 && i == 1)).then_some(d)))
            })
        });
        let secs = start.map_or(0, |s| s.0) as f64 / timescale as f64;
        let len = start.and_then(|s| s.1).filter(|d| *d > 0).zip(movie_scale.filter(|m| *m > 0)).map(|(d, m)| d as f64 / m as f64);
        match handler {
            b"vide" if !got_v => {
                e.video = secs;
                e.video_len = len;
                got_v = true;
            }
            b"soun" if !got_a => {
                e.audio = secs;
                e.audio_len = len;
                got_a = true;
            }
            _ => {}
        }
    }
    (got_v || got_a).then_some(e)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sound_before_the_start_is_dropped_either_way() {
        let p = 1024.0 / 48000.0;
        // Windows without and with the edit list applied, and starting right at it.
        assert_eq!(Measured::new(0.0, p), Measured { shift: p, lead: p });
        assert_eq!(Measured::new(-p, 0.0), Measured { shift: 0.0, lead: p });
        assert_eq!(Measured::new(0.0, 0.0), Measured { shift: 0.0, lead: 0.0 });
    }

    /// A packet as Windows gives it.
    fn with_start_codes(data: &[u8], nal_length: Option<usize>) -> Vec<u8> {
        match nal_length {
            Some(n) => crate::types::length_nals(data, n).into_iter().flat_map(|n| [&[0, 0, 0, 1], n].concat()).collect(),
            None => data.to_vec(),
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
            assert_eq!(mp4_edits(&f).map_or(0.0, |e| e.video), 0.0, "{name}");
            let mut ours = Packets::open(&f, true).unwrap().unwrap();
            while ours.same_at(&[], ours.dts.max(0.0)).is_ok() && ours.dts < f64::MAX {}
            let want = ours.read.iter().map(|(t, _)| *t).fold(f64::MAX, f64::min);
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

    /// The packets tell whether Windows applies the edit list (nothing is assumed), the same
    /// way for every file; in silence, where all packets are alike, they don't.
    #[test]
    fn edit_list_shift_is_measured() {
        let Some(ff) = ffmpeg() else { return };
        let dir = tempfile::tempdir().unwrap();
        let src = ["-f", "lavfi", "-i", "testsrc2=size=160x120:rate=30:duration=3", "-f", "lavfi", "-i", "sine=frequency=440:sample_rate=48000:duration=3", "-pix_fmt", "yuv420p"];
        let full = dir.path().join("full.mp4");
        run(&ff, &[&src[..], &["-c:v", "libx264", "-g", "60", "-c:a", "aac", full.to_str().unwrap()]].concat());
        // A copy from inside a GOP: the edit starts long after the first packet.
        let cut = dir.path().join("cut.mp4");
        run(&ff, &["-ss", "1.3", "-i", full.to_str().unwrap(), "-c", "copy", cut.to_str().unwrap()]);
        let hevc = dir.path().join("hevc.mp4");
        run(&ff, &[&src[..], &["-c:v", "libx265", "-x265-params", "log-level=error", "-tag:v", "hvc1", "-c:a", "aac", hevc.to_str().unwrap()]].concat());
        let mut applied = Vec::new();
        for f in [&full, &cut, &hevc] {
            let e = mp4_edits(f).unwrap();
            for (stream, listed) in [(VIDEO, e.video), (AUDIO, e.audio)] {
                assert!(listed > 0.0, "{}: no edit list on stream {stream:#x}", f.display());
                // A fresh reader with nothing set up, as `open_with` measures.
                let mut r = Reader::open_mf(f, false, false).unwrap();
                let m = r.try_measure(f, stream, listed).unwrap().unwrap_or_else(|| panic!("{}: not found out, stream {stream:#x}", f.display()));
                eprintln!("{}: stream {stream:#x} listed {listed:.4}: {m:?}", f.file_name().unwrap().to_string_lossy());
                applied.push(m.shift == 0.0);
            }
        }
        // Both kinds of Windows, from our own packets: times without the edit list applied
        // (`listed` ahead, from the first packet stored), with it applied, and with it applied
        // by starting at 0. Seen on this computer is only one of them.
        for f in [&full, &cut, &hevc] {
            let e = mp4_edits(f).unwrap();
            for (video, listed) in [(true, e.video), (false, e.audio)] {
                let feed = |shift: f64, from: f64| {
                    let mut p = Packets::open(f, video).unwrap().unwrap();
                    while p.same_at(&[], p.dts.max(0.0)).is_ok() && p.dts < f64::MAX {}
                    let mut v = p.read.into_iter().filter(|(t, _)| *t >= from).map(|(t, d)| (with_start_codes(&d, p.nal_length), t + shift)).collect::<Vec<_>>().into_iter();
                    Packets::open(f, video).unwrap().unwrap().compare(listed, || Ok(v.next())).unwrap().unwrap()
                };
                let name = format!("{} video {video}", f.display());
                assert_eq!(feed(listed, f64::MIN).shift, listed, "{name}: not applied");
                assert_eq!(feed(0.0, f64::MIN).shift, 0.0, "{name}: applied");
                let m = feed(0.0, 0.0);
                assert_eq!((m.shift, m.lead), (0.0, 0.0), "{name}: applied, from 0");
            }
        }
        assert!(applied.iter().all(|a| *a == applied[0]), "{applied:?}");
        let silent = dir.path().join("silent.mp4");
        run(&ff, &["-f", "lavfi", "-i", "anullsrc=r=48000:cl=stereo", "-t", "2", "-c:a", "aac", silent.to_str().unwrap()]);
        let listed = mp4_edits(&silent).unwrap().audio;
        let mut r = Reader::open_mf(&silent, false, false).unwrap();
        eprintln!("silent.mp4: {:?}", r.try_measure(&silent, AUDIO, listed).unwrap());
        assert!([0.0, listed].contains(&r.measure(&silent, AUDIO, listed).shift));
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
            let (r, pics, samples, first, last) = match std::panic::catch_unwind(|| count(&out)) {
                Ok(v) => v,
                Err(_) if fourcc == "VP90" => {
                    eprintln!("{name}: Windows has no VP9 decoder here (needs the Store extension); libvpx covers it");
                    continue;
                }
                Err(e) => std::panic::resume_unwind(e),
            };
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
