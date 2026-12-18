//! Decoding video and sound files with the system's own decoders: Media Foundation on
//! Windows, GStreamer on Linux. Pictures come out as NV12 (those of our own decoders as the
//! stream has them) and sound as interleaved f32, with
//! the times FFmpeg's demuxers give (edit lists, encoder priming and padding applied).

/// What the file's picture stream is.
#[derive(Debug, Clone, PartialEq)]
pub struct VideoInfo {
    /// The visible size.
    pub width: u32,
    pub height: u32,
    /// Coded size and row length of the NV12 buffers.
    pub coded_width: u32,
    pub coded_height: u32,
    pub stride: u32,
    /// Top left of the visible part inside the coded picture.
    pub offset_x: u32,
    pub offset_y: u32,
    /// Frames per second, when the file says.
    pub fps: Option<(u32, u32)>,
    /// BT.709 rather than BT.601 colours (the stream says so).
    pub bt709: bool,
    /// Full-range (0-255) YUV.
    pub full_range: bool,
    /// The codec, by FFmpeg's name for it (h264, hevc, vp9, av1...).
    pub codec: String,
}

impl VideoInfo {
    /// How long a picture is shown, in seconds (0: the file doesn't say).
    pub fn frame(&self) -> f64 {
        self.fps.map_or(0.0, |f| f.1 as f64 / f.0 as f64)
    }
}

/// What a block of sound is.
#[derive(Debug, Clone, PartialEq)]
pub struct AudioInfo {
    pub sample_rate: u32,
    pub channels: u16,
    /// The channels' positions as FFmpeg's decoder reports them (`AV_CH_*` bits in the order
    /// of the samples); 0 when unknown (FFmpeg's default layout for the count).
    pub channel_mask: u64,
    pub codec: String,
    /// How it is mixed down, when the sound itself says.
    pub mix: Option<crate::audio::resample::MixLevels>,
}

/// One decoded picture.
pub struct Picture {
    pub pixels: Pixels,
    /// Seconds from the start of the file.
    pub time: f64,
    /// Two fields taken one after the other, as far as it is known: whether the top one came
    /// first.
    pub interlaced: Option<bool>,
}

pub enum Pixels {
    /// NV12 by the system's decoders: `stride` bytes per row, `coded_height` rows of Y then the
    /// interleaved UV rows.
    Nv12(Vec<u8>),
    /// The visible part as the stream has it, by our own decoders.
    Planes(crate::types::VideoFrame),
}

/// What would help with `codec`, as the rest of the message that it can't be decoded.
fn remedy(codec: &str) -> String {
    #[cfg(all(windows, feature = "platform"))]
    if let Some(a) = crate::win::mf::advice(codec) {
        return format!(": {a}");
    }
    let _ = codec;
    String::new()
}

/// A video stream nothing here can decode. Never to be taken for a file without pictures: the
/// converter would leave them out without a word.
#[derive(Debug, Clone, PartialEq)]
pub struct UndecodableVideo {
    /// FFmpeg's name for the codec, or the container's.
    pub codec: String,
}

impl std::fmt::Display for UndecodableVideo {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "this computer can't decode its video ({}){}", self.codec, remedy(&self.codec))
    }
}

impl std::error::Error for UndecodableVideo {}

/// A sound stream nothing here can decode. The converter stops at it, for the same reason.
#[derive(Debug, Clone, PartialEq)]
pub struct UndecodableSound {
    /// FFmpeg's name for the codec, or the container's.
    pub codec: String,
}

impl std::fmt::Display for UndecodableSound {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "this computer can't decode its sound ({}){}", self.codec, remedy(&self.codec))
    }
}

impl std::error::Error for UndecodableSound {}

/// The codec of the first sound track of `path`, when it has one and one of our readers knows.
pub(crate) fn sound_codec(path: &std::path::Path) -> Option<String> {
    let Some(d) = crate::demux::any::Demuxer::open(path).ok().flatten() else { return crate::demux::es::sound_codec(path) };
    let t = d.tracks().iter().find(|t| t.is_audio())?;
    let (name, tag) = (crate::remux::codec_name(t), t.codec_tag.trim());
    Some(if name == "unknown" && !tag.is_empty() { tag.to_string() } else { name.to_string() })
}

/// The codec of the first video track of `path`, when it has one and one of our readers knows.
pub(crate) fn video_codec(path: &std::path::Path) -> Option<String> {
    let Some(d) = crate::demux::any::Demuxer::open(path).ok().flatten() else {
        return crate::demux::es::video_start(path).map(|v| v.codec).filter(|c| !c.is_empty()).or_else(|| crate::demux::ogg_video_codec(path)).map(String::from);
    };
    let t = d.tracks().iter().find(|t| t.is_video())?;
    let (name, tag) = (crate::remux::codec_name(t), t.codec_tag.trim());
    Some(if name == "unknown" && !tag.is_empty() { tag.to_string() } else { name.to_string() })
}

/// Tests: whether OpenH264 decodes H.264 here. It gets B-pictures with divided
/// macroblocks wrong by a few levels (2.3.1, as Debian 12 has it), so what is made of them can't
/// be compared with FFmpeg's byte for byte. It takes no interlaced pictures, and a computer with
/// only it has no decoder for MPEG-4 either: files of those kinds are errors that say so.
#[cfg(test)]
pub(crate) fn by_openh264() -> bool {
    #[cfg(target_os = "linux")]
    return crate::linux::gst::gst().is_ok_and(crate::linux::decode::only_openh264);
    #[cfg(not(target_os = "linux"))]
    false
}

/// Tests: what keeps x264 from making the pictures OpenH264 gets wrong, where that decodes them.
#[cfg(test)]
pub(crate) fn for_openh264() -> &'static [&'static str] {
    if by_openh264() { &["-x264-params", "partitions=none"] } else { &[] }
}

/// Tests: codecs the system's decoders are to refuse, as on a computer that lacks them (FFmpeg's
/// names, separated by commas). `CAPTARE_TEST_NO_DECODER` sets them for a whole test run.
#[cfg(test)]
pub(crate) mod lacking {
    use std::cell::RefCell;

    thread_local! {
        static CODECS: RefCell<String> = RefCell::new(std::env::var("CAPTARE_TEST_NO_DECODER").unwrap_or_default());
    }

    pub fn lacks(codec: &str) -> bool {
        CODECS.with_borrow(|c| c.split(',').any(|c| c == codec))
    }

    /// Runs `f` without the system's decoders for `codecs` on this thread.
    pub fn without<T>(codecs: &str, f: impl FnOnce() -> T) -> T {
        struct Back(String);
        impl Drop for Back {
            fn drop(&mut self) {
                CODECS.set(std::mem::take(&mut self.0));
            }
        }
        let _back = Back(CODECS.replace(codecs.to_string()));
        f()
    }
}

/// An error in place of the system's decoder for `codec` while a test hides it.
pub(crate) fn check_system_has(codec: &str) -> anyhow::Result<()> {
    #[cfg(test)]
    if lacking::lacks(codec) {
        anyhow::bail!("{codec} is hidden by a test");
    }
    let _ = codec;
    Ok(())
}

/// FFmpeg's name for a codec from Media Foundation's subtype (fourcc or WAVE format tag) or
/// GStreamer's caps name; unknown names stay as they are, lower-cased.
pub fn codec_name(system: &str) -> String {
    match system {
        // 3f40f4f0: MFVideoFormat_H264_ES (MPEG-TS).
        "H264" | "3f40f4f0" | "video/x-h264" => "h264",
        "HEVC" | "HEVS" | "H265" | "video/x-h265" => "hevc",
        "VP80" | "video/x-vp8" => "vp8",
        "VP90" | "video/x-vp9" => "vp9",
        "AV01" | "video/x-av1" => "av1",
        "MP4V" | "MP4S" | "M4S2" | "XVID" | "DIVX" | "DX50" | "video/mpeg" | "video/x-divx" => "mpeg4",
        // MFVideoFormat_MPEG2.
        "e06d8026" => "mpeg2video",
        "MPG1" | "MP1V" => "mpeg1video",
        "H263" | "video/x-h263" => "h263",
        "theo" | "video/x-theora" => "theora",
        "WMV3" => "wmv3",
        "WVC1" => "vc1",
        "MJPG" | "image/jpeg" => "mjpeg",
        // WAVE_FORMAT_MPEG_HEAAC, WAVE_FORMAT_MPEGLAYER3, WAVE_FORMAT_FLAC, WAVE_FORMAT_PCM,
        // IEEE float, Opus, WMA 2 / Pro, Dolby AC-3.
        "00001610" | "audio/mpeg4" => "aac",
        "00000055" => "mp3",
        "0000f1ac" | "audio/x-flac" => "flac",
        "00000001" => "pcm_s16le",
        "00000003" => "pcm_f32le",
        "0000704f" | "Opus" | "audio/x-opus" => "opus",
        "00000161" => "wmav2",
        "00000162" => "wmapro",
        "00002000" | "audio/x-ac3" => "ac3",
        "audio/x-vorbis" => "vorbis",
        // WAVE_FORMAT_MPEG, the others by GStreamer's names.
        "00000050" => "mp2",
        "audio/x-eac3" => "eac3",
        "audio/x-dts" | "00002001" | "00000008" => "dts",
        "audio/x-true-hd" => "truehd",
        "audio/x-alac" | "00006c61" => "alac",
        "audio/x-wma" => "wma",
        other => return other.to_ascii_lowercase(),
    }
    .to_string()
}

#[cfg(windows)]
pub use crate::win::decode::Reader;

#[cfg(target_os = "linux")]
pub use crate::linux::decode::Reader;

/// The (sample rate, channels) of a sound track's decoded samples, as FFmpeg's decoder gives
/// them: for AAC from its AudioSpecificConfig (SBR doubles the rate; one channel with SBR is
/// decoded as stereo), else the track's own.
pub fn audio_output(t: &crate::types::Track) -> (u32, u16) {
    let crate::types::TrackKind::Audio { sample_rate, channels } = t.kind else { return (0, 0) };
    match t.codec {
        crate::types::Codec::Aac => crate::audio::asc::decoded(&t.extradata).map_or((sample_rate, channels), |(r, c)| (r, c as u16)),
        _ => (sample_rate, channels),
    }
}

/// `audio_output`, and for AAC what the decoder itself gives after the track's first packet
/// (as FFmpeg reports it once avformat_find_stream_info has decoded a frame): only that
/// finds SBR and parametric stereo signalled in the stream alone (implicit HE-AAC), which
/// raise the rate and the channel count. Reads one packet of a separately opened file.
pub fn audio_output_probed(path: &std::path::Path, track: usize) -> anyhow::Result<AudioInfo> {
    let mut demux = crate::demux::any::Demuxer::open_known(path)?;
    let t = demux.tracks().get(track).ok_or_else(|| anyhow::anyhow!("no track {track}"))?.clone();
    let (rate, channels) = audio_output(&t);
    let mut info = AudioInfo { sample_rate: rate, channels, channel_mask: 0, codec: crate::remux::codec_name(&t).to_string(), mix: None };
    // libopusdec.c and vorbisdec.c: Vorbis layouts up to 8 channels
    if matches!(t.codec, crate::types::Codec::Opus | crate::types::Codec::Vorbis) {
        info.channel_mask = crate::audio::resample::ch::vorbis_layout(channels as usize);
    }
    if !OwnSound::takes(&t) {
        return Ok(info);
    }
    // Vorbis' and Opus' headers say it all.
    if matches!(t.codec, crate::types::Codec::Vorbis | crate::types::Codec::Opus) {
        if let Some(d) = OwnSound::new(&t)? {
            d.update(&mut info);
        }
        return Ok(info);
    }
    // the first packets that give audio (as FFmpeg probes: a packet that gives none, such as
    // an error, leaves the format as signalled)
    let mut tried = 0;
    while let Some((pkt, _)) = demux.next()? {
        if pkt.track != track {
            continue;
        }
        let Some(mut d) = OwnSound::new(&t)? else { break };
        if d.decode(&pkt.data).is_ok_and(|s| !s.is_empty()) {
            d.update(&mut info);
            return Ok(info);
        }
        tried += 1;
        if tried == 8 {
            break;
        }
    }
    Ok(info)
}

/// Sound Captare decodes itself, whatever the system's decoders are.
pub enum OwnSound {
    Aac(Box<crate::audio::aac::dec::AacDecoder>),
    Ac3(Box<crate::audio::ac3::Ac3Decoder>),
    Flac(crate::audio::flac::Decoder),
    Vorbis(Box<crate::audio::vorbis::dec::Decoder>),
    Pcm(crate::audio::pcm::Pcm),
    /// libopus, as on Windows and as FFmpeg's `-c:a libopus`: GStreamer's opusdec ends the
    /// last frame otherwise. (The pre-skip is left to [`AudioTrim`].)
    #[cfg(all(target_os = "linux", feature = "worker"))]
    Opus(captare_codecs::opus::Decoder),
}

impl OwnSound {
    pub fn takes(t: &crate::types::Track) -> bool {
        matches!(t.codec, crate::types::Codec::Aac | crate::types::Codec::Flac | crate::types::Codec::Vorbis) || is_ac3(t) || pcm(t).is_some() || cfg!(all(target_os = "linux", feature = "worker")) && t.codec == crate::types::Codec::Opus
    }

    /// `None` for a track whose sound is not decoded here.
    pub fn new(t: &crate::types::Track) -> anyhow::Result<Option<OwnSound>> {
        Ok(if t.codec == crate::types::Codec::Aac {
            Some(OwnSound::Aac(Box::new(aac_decoder(t)?)))
        } else if is_ac3(t) {
            Some(OwnSound::Ac3(Box::default()))
        } else if t.codec == crate::types::Codec::Flac {
            Some(OwnSound::Flac(crate::audio::flac::Decoder::new(&t.extradata)?))
        } else if t.codec == crate::types::Codec::Vorbis {
            Some(OwnSound::vorbis(&t.extradata)?)
        } else if cfg!(all(target_os = "linux", feature = "worker")) && t.codec == crate::types::Codec::Opus {
            #[cfg(all(target_os = "linux", feature = "worker"))]
            return Ok(Some(OwnSound::Opus(captare_codecs::opus::Decoder::new(&t.extradata)?)));
            #[cfg(not(all(target_os = "linux", feature = "worker")))]
            None
        } else {
            pcm(t).map(OwnSound::Pcm)
        })
    }

    /// Of the headers as Matroska has them.
    pub fn vorbis(headers: &[u8]) -> anyhow::Result<OwnSound> {
        let h = crate::audio::vorbis::headers(headers).ok_or_else(|| anyhow::anyhow!("broken Vorbis headers"))?;
        Ok(OwnSound::Vorbis(Box::new(crate::audio::vorbis::dec::Decoder::new(h)?)))
    }

    /// The packet's samples, interleaved; none when it gives nothing.
    pub fn decode(&mut self, data: &[u8]) -> anyhow::Result<Vec<f32>> {
        match self {
            OwnSound::Aac(d) => d.decode(data),
            // FFmpeg reports a packet it can't use and goes on with the next.
            OwnSound::Ac3(d) => Ok(d.decode(data).unwrap_or_else(|e| {
                log::debug!("AC-3: {e:#}");
                Vec::new()
            })),
            // What follows a broken frame keeps its place.
            OwnSound::Flac(d) => Ok(d.decode(data).unwrap_or_else(|e| {
                log::debug!("FLAC: {e:#}");
                vec![0.0; d.samples(data) as usize * d.channels() as usize]
            })),
            OwnSound::Vorbis(d) => Ok(d.decode(data)),
            OwnSound::Pcm(d) => Ok(d.decode(data)),
            #[cfg(all(target_os = "linux", feature = "worker"))]
            OwnSound::Opus(d) => d.decode(data),
        }
    }

    /// After a seek.
    pub fn flush(&mut self) {
        match self {
            OwnSound::Aac(d) => d.flush(),
            OwnSound::Ac3(d) => d.flush(),
            OwnSound::Flac(_) | OwnSound::Pcm(_) => {}
            OwnSound::Vorbis(d) => d.flush(),
            #[cfg(all(target_os = "linux", feature = "worker"))]
            OwnSound::Opus(d) => {
                d.reset();
                d.set_skip(0);
            }
        }
    }

    /// How many channels the samples last given have.
    #[cfg(target_os = "linux")]
    pub fn channels(&self) -> usize {
        match self {
            OwnSound::Aac(d) => d.channels() as usize,
            OwnSound::Ac3(d) => d.channels() as usize,
            OwnSound::Flac(d) => d.channels() as usize,
            OwnSound::Vorbis(d) => d.channels() as usize,
            OwnSound::Pcm(d) => d.channels(),
            #[cfg(feature = "worker")]
            OwnSound::Opus(d) => d.channels() as usize,
        }
    }

    /// Puts what the samples last given are into `info`: a broadcast may change from stereo
    /// to 5.1 and back. Says whether the rate or the channels changed.
    pub fn update(&self, info: &mut AudioInfo) -> bool {
        let (rate, channels, mask, mix) = match self {
            OwnSound::Aac(d) => (d.sample_rate(), d.channels(), d.channel_mask(), None),
            OwnSound::Ac3(d) => (d.sample_rate(), d.channels(), d.channel_mask(), d.mix()),
            OwnSound::Flac(d) => (d.sample_rate(), d.channels(), d.channel_mask(), None),
            OwnSound::Vorbis(d) => (d.sample_rate(), d.channels(), d.channel_mask(), None),
            OwnSound::Pcm(d) => return d.update(info),
            #[cfg(all(target_os = "linux", feature = "worker"))]
            OwnSound::Opus(d) => (48000, d.channels() as u16, crate::audio::resample::ch::vorbis_layout(d.channels() as usize), None),
        };
        let changed = (info.sample_rate, info.channels) != (rate, channels);
        (info.sample_rate, info.channels, info.channel_mask, info.mix) = (rate, channels, mask, mix);
        changed
    }
}

/// Plain samples, other than the two kinds that have a [`crate::types::Codec`] of their own.
fn pcm(t: &crate::types::Track) -> Option<crate::audio::pcm::Pcm> {
    let crate::types::TrackKind::Audio { sample_rate, channels } = t.kind else { return None };
    (t.codec == crate::types::Codec::Other).then(|| crate::audio::pcm::Pcm::new(crate::remux::codec_name(t), sample_rate, channels))?
}

/// AC-3 or E-AC-3.
pub fn is_ac3(t: &crate::types::Track) -> bool {
    t.is_audio() && matches!(crate::remux::codec_name(t), "ac3" | "eac3")
}

/// Captare's AAC decoder for a track: from its AudioSpecificConfig, else (none in the
/// container) from its rate and channel count, as FFmpeg does.
pub fn aac_decoder(t: &crate::types::Track) -> anyhow::Result<crate::audio::aac::dec::AacDecoder> {
    use crate::audio::aac::dec::AacDecoder;
    let crate::types::TrackKind::Audio { sample_rate, channels } = t.kind else { anyhow::bail!("not a sound track") };
    if t.extradata.is_empty() { AacDecoder::from_params(sample_rate, channels) } else { AacDecoder::new(&t.extradata) }
}

/// [`packet_samples`] of a track's packets, one after the other.
pub struct PacketSamples {
    track: crate::types::Track,
    vorbis: Option<crate::audio::vorbis::Sizes>,
    flac: Option<crate::audio::flac::Info>,
}

impl PacketSamples {
    pub fn new(track: &crate::types::Track) -> PacketSamples {
        let vorbis = if track.codec == crate::types::Codec::Vorbis { crate::audio::vorbis::headers(&track.extradata).and_then(crate::audio::vorbis::Sizes::new) } else { None };
        let flac = if track.codec == crate::types::Codec::Flac { crate::audio::flac::Info::new(&track.extradata) } else { None };
        PacketSamples { track: track.clone(), vorbis, flac }
    }

    pub fn of(&mut self, pkt: &crate::types::Packet) -> u64 {
        match (&mut self.vorbis, &self.flac) {
            (Some(v), _) => v.packet(&pkt.data) as u64,
            (_, Some(f)) => crate::audio::flac::header(&pkt.data, f).map_or(0, |h| h.samples as u64),
            _ => packet_samples(&self.track, pkt),
        }
    }

    /// After a seek.
    pub fn reset(&mut self) {
        if let Some(v) = &mut self.vorbis {
            v.reset();
        }
    }
}

/// Packets the decoders take before they give anything: Vorbis' first one only starts them.
pub fn first_packets(track: &crate::types::Track) -> u32 {
    (track.codec == crate::types::Codec::Vorbis) as u32
}

/// MP2 in Matroska, or in an MP4 (which calls it MP3).
pub fn is_mp2(t: &crate::types::Track) -> bool {
    t.is_audio() && (crate::remux::codec_name(t) == "mp2" || t.codec == crate::types::Codec::Mp3 && t.codec_tag == "mp2 ")
}

/// Samples per channel in one audio packet, as FFmpeg's decoders give them.
fn packet_samples(track: &crate::types::Track, pkt: &crate::types::Packet) -> u64 {
    use crate::types::{Codec, TrackKind};
    let (rate, ch) = match track.kind {
        TrackKind::Audio { sample_rate, channels } => (sample_rate as i64, channels.max(1) as usize),
        _ => return 0,
    };
    let from_duration = || if pkt.duration > 0 { crate::types::rescale(pkt.duration, rate * track.time_base.num, track.time_base.den).max(0) as u64 } else { 0 };
    match track.codec {
        Codec::Opus => crate::mux::ogg::opus_packet_samples(&pkt.data).map_or_else(from_duration, |n| n as u64),
        Codec::PcmS16le => (pkt.data.len() / 2 / ch) as u64,
        Codec::PcmF32le => (pkt.data.len() / 4 / ch) as u64,
        _ if is_mp2(track) => 1152,
        Codec::Other if is_ac3(track) => crate::audio::ac3::packet_samples(&pkt.data) as u64,
        // A whole frame comes out, however long the packet is said to last: shorter (the last one,
        // or those a joined file squeezes in), longer before a hole, or in whole milliseconds.
        Codec::Aac => crate::audio::asc::frame_size(&track.extradata).unwrap_or(1024) as u64,
        Codec::Mp3 if rate >= 32000 => 1152,
        Codec::Mp3 => 576,
        _ => pcm(track).map_or_else(from_duration, |p| (pkt.data.len() / p.frame()) as u64),
    }
}

/// FFmpeg's trimming of decoded sound, counted in samples: the codec delay (Matroska
/// CodecDelay, Opus pre-skip, an MP4 edit list's start) is dropped at the start, the last
/// packet's discard padding at the end, and the sound's times follow from the count.
#[derive(Debug, Clone)]
pub struct AudioTrim {
    rate: f64,
    channels: usize,
    /// Samples still to drop at the start; `None` until the first packet says (MP4: the
    /// samples before 0).
    skip: Option<u64>,
    /// Packets the decoder swallows before its first output (Vorbis: one), whose samples are
    /// then not in its output either.
    delay: u32,
    snap: bool,
    /// The whole start delay (for the end limit), once known.
    skip_total: Option<u64>,
    base: Option<f64>,
    pushed: u64,
    cap: Option<u64>,
    out: u64,
    initial: (Option<u64>, u32),
    /// Where the next packet's sound belongs when it follows on, seconds.
    next: Option<f64>,
    /// What gaps and steps back in the packets' times add to the counted ones.
    moved: f64,
}

impl AudioTrim {
    /// `skip`: the start delay in samples when the container gives it (Matroska), else
    /// `None` to take the samples before time 0 from the first packet. `snap`: times are
    /// rounded to milliseconds (Matroska), so a start within 1.5 ms of 0 is 0.
    pub fn new(rate: u32, channels: u16, skip: Option<u64>, decoder_delay: u32, snap: bool) -> AudioTrim {
        AudioTrim { rate: rate as f64, channels: channels.max(1) as usize, skip, delay: decoder_delay, snap, skip_total: None, base: None, pushed: 0, cap: None, out: 0, initial: (skip, decoder_delay), next: None, moved: 0.0 }
    }

    /// After seeking: from the start everything applies again; elsewhere no start delay, unless the first packet is before 0.
    pub fn restart(&mut self, at_start: bool) {
        let (skip, delay) = self.initial;
        *self = AudioTrim { skip: if at_start { skip } else { None }, delay, skip_total: None, base: None, pushed: 0, cap: None, out: 0, next: None, moved: 0.0, ..self.clone() };
    }

    /// The samples are of another rate or channel count from here on.
    pub fn reformat(&mut self, rate: u32, channels: u16) {
        if let Some(b) = &mut self.base {
            *b += self.out as f64 / self.rate;
            (self.out, self.pushed, self.skip_total) = (0, 0, Some(0));
        }
        (self.rate, self.channels) = (rate as f64, channels.max(1) as usize);
    }

    /// A packet of `samples` at `time` seconds went into the decoder, `discard` samples of it
    /// not to be played (the last packet).
    pub fn on_packet(&mut self, time: f64, samples: u64, discard: u32) {
        // (A seek may also land on the track's first packet.)
        let initial = self.initial.0;
        let skip = *self.skip.get_or_insert_with(|| if time < 0.0 { initial.unwrap_or((-time * self.rate).round() as u64) } else { 0 });
        if self.delay > 0 {
            self.delay -= 1;
            self.skip = Some(skip.saturating_sub(samples));
            // The swallowed packet's time moves the start along.
            return;
        }
        let skip = *self.skip_total.get_or_insert(skip);
        if self.base.is_none() {
            let b = time + skip as f64 / self.rate;
            self.base = Some(if self.snap && b.abs() < 0.0015 && (skip > 0 || time <= 0.0) { 0.0 } else { b });
        }
        self.pushed += samples;
        if discard > 0 {
            self.cap = Some(self.pushed.saturating_sub(skip + discard as u64));
        }
    }

    /// The packet last put in, at `time`, gave `samples` by itself: where it does not follow on
    /// from the one before (by more than 1.5 of its container's `tick`s), its sound is at the
    /// packet's own time, as FFmpeg has it. Files joined without encoding again go back in time.
    pub fn follow(&mut self, time: f64, samples: usize, tick: f64) {
        let expected = self.next.unwrap_or(time);
        let at = if (time - expected).abs() > 1.5 * tick.max(1.0 / self.rate) {
            // (Of sound an edit hides, what comes before 0 still is.)
            if self.out == 0 && self.initial.0.is_none() && self.skip.is_some_and(|s| s > 0) {
                self.skip = Some((-time * self.rate).round().max(0.0) as u64);
            }
            let left = if self.out == 0 { self.skip.unwrap_or(0) } else { 0 };
            self.moved = time + left as f64 / self.rate - self.base.unwrap_or(0.0) - self.out as f64 / self.rate;
            time
        } else {
            expected
        };
        self.next = Some(at + samples as f64 / self.rate);
    }

    /// Trim one decoded block (interleaved). `None` when nothing of it is played.
    pub fn apply(&mut self, mut s: Vec<f32>) -> Option<(Vec<f32>, f64)> {
        let ch = self.channels;
        if let Some(skip) = &mut self.skip
            && *skip > 0
        {
            let n = (*skip as usize).min(s.len() / ch);
            s.drain(..n * ch);
            *skip -= n as u64;
        }
        if let Some(cap) = self.cap {
            let keep = (cap.saturating_sub(self.out) as usize).min(s.len() / ch);
            s.truncate(keep * ch);
        }
        if s.is_empty() {
            return None;
        }
        let t = self.base.unwrap_or(0.0) + self.out as f64 / self.rate + self.moved;
        self.out += (s.len() / ch) as u64;
        Some((s, t.max(0.0)))
    }

    /// Everything that is played has come out.
    pub fn done(&self) -> bool {
        self.cap.is_some_and(|c| self.out >= c)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::filter::reftool::{edited, ffmpeg};

    /// The visible luma of a picture.
    fn luma(v: &VideoInfo, p: &Picture) -> Vec<u8> {
        let data = match &p.pixels {
            Pixels::Nv12(d) => d,
            Pixels::Planes(f) => return f.planes[0].clone(),
        };
        (0..v.height).flat_map(|r| &data[((r + v.offset_y) * v.stride + v.offset_x) as usize..][..v.width as usize]).copied().collect()
    }

    /// FFmpeg's pictures of a 160x96 file (their luma), one after the other, and their times,
    /// which count from the first of all streams.
    fn reference(ff: &crate::filter::reftool::RefFfmpeg, f: &str) -> (Vec<u8>, Vec<f64>) {
        let yuv = ff.run(&["-v", "error", "-i", f, "-fps_mode", "passthrough", "-f", "rawvideo", "-pix_fmt", "yuv420p", "-"]);
        let crc = ff.run(&["-v", "error", "-i", f, "-map", "0:v", "-map", "0:a?", "-fps_mode", "passthrough", "-enc_time_base:v", "1:1000", "-f", "framecrc", "-"]);
        let times: Vec<f64> = String::from_utf8_lossy(&crc).lines().filter_map(|l| l.strip_prefix("0,")).map(|l| l.split(',').nth(1).unwrap().trim().parse::<f64>().unwrap() / 1000.0).collect();
        let pictures = yuv.as_chunks::<{ 160 * 96 * 3 / 2 }>().0.iter().flat_map(|p| p[..160 * 96].iter().copied()).collect::<Vec<u8>>();
        assert_eq!(pictures.len(), times.len() * 160 * 96, "{f}");
        (pictures, times)
    }

    /// The luma of FFmpeg's pictures of a 160x96 file, one after the other.
    fn lumas(ff: &crate::filter::reftool::RefFfmpeg, f: &str) -> Vec<u8> {
        let yuv = ff.run(&["-v", "error", "-i", f, "-map", "0:v", "-fps_mode", "passthrough", "-f", "rawvideo", "-pix_fmt", "yuv420p", "-"]);
        yuv.as_chunks::<{ 160 * 96 * 3 / 2 }>().0.iter().flat_map(|p| p[..160 * 96].iter().copied()).collect()
    }

    /// Which of `all` the picture is.
    fn which(all: &[u8], size: usize, luma: &[u8]) -> usize {
        let far = |f: &[u8]| f.iter().zip(luma).map(|(a, b)| a.abs_diff(*b) as u64).sum::<u64>();
        all.chunks_exact(size).enumerate().min_by_key(|(_, f)| far(f)).unwrap().0
    }

    /// Damaged files of every container, cut off and with bytes changed: the colour notes and
    /// shape are read, pictures and sound decoded, a place in the file looked for and the
    /// player's picture made, with errors at worst and in a bounded time. `CAPTARE_TEST_ROUNDS`
    /// runs more, `CAPTARE_TEST_ONLY` only the files named. (On Linux GStreamer reads the files
    /// our demuxer refuses, and its AV1 parser aborts on a few of these: 1.22 does in `d.mp4`
    /// from some 100 rounds on, as `gst-launch-1.0` with the same file.)
    #[test]
    fn damaged_video_files_are_harmless() {
        let Some(ff) = ffmpeg() else { return };
        let x265 = &["-c:v", "libx265", "-x265-params", "log-level=error:keyint=15", "-c:a", "aac"][..];
        let aom = &["-c:v", "libaom-av1", "-cpu-used", "8", "-g", "15", "-c:a", "libopus"][..];
        let mpeg = &["-c:v", "mpeg2video", "-g", "15", "-c:a", "mp2"][..];
        let vp8 = &["-c:v", "libvpx", "-deadline", "realtime", "-g", "15", "-c:a", "libvorbis"][..];
        let mut files: Vec<(&str, &[&str])> = vec![
            ("a.mp4", x265),
            ("b.mkv", x265),
            ("c.ts", x265),
            ("d.mp4", aom),
            ("e.webm", aom),
            ("f.webm", vp8),
            // (Not H.264 in MKV: Windows' own Matroska reader, mfmkvsrcsnk.dll, crashes at a seek in
            // some damaged files. It only reads the pictures other decoders here don't take.)
            ("m.mp4", &["-c:v", "libx264", "-g", "15", "-c:a", "flac"]),
            ("n.avi", &["-c:v", "libx264", "-g", "15", "-c:a", "libmp3lame"]),
            ("g.mp4", &["-c:v", "libvpx-vp9", "-deadline", "realtime", "-cpu-used", "8", "-g", "15", "-c:a", "ac3"]),
            ("h.mpg", mpeg),
            ("i.mpg", &["-c:v", "mpeg2video", "-g", "15", "-an"]),
            ("j.ts", mpeg),
            ("k.avi", &["-c:v", "mpeg4", "-g", "15", "-c:a", "ac3"]),
            ("p.ts", &["-c:v", "libx264", "-g", "15", "-c:a", "aac"]),
            ("q.mpg", &["-c:v", "libx264", "-g", "15", "-c:a", "mp2", "-f", "vob"]),
            ("o.flv", &["-c:v", "libx264", "-g", "15", "-c:a", "aac"]),
        ];
        if cfg!(windows) {
            files.push(("l.wmv", &["-c:v", "wmv2", "-g", "15", "-c:a", "wmav2"]));
        }
        let mut seed = 7u32;
        let mut rand = |n: usize| {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 8) as usize % n.max(1)
        };
        let rounds = std::env::var("CAPTARE_TEST_ROUNDS").ok().and_then(|v| v.parse().ok()).unwrap_or(1) * 24;
        let only = std::env::var("CAPTARE_TEST_ONLY").unwrap_or_default();
        for (name, codecs) in files.into_iter().filter(|(name, _)| only.is_empty() || only.split(',').any(|o| o == *name)) {
            let f = ff.path(name);
            ff.run(&[&["-v", "error", "-f", "lavfi", "-i", "testsrc2=size=176x144:rate=25:duration=1.6", "-f", "lavfi", "-i", "sine=duration=1.6:sample_rate=48000", "-pix_fmt", "yuv420p", "-map", "0:v", "-map", "1:a"][..], codecs, &[&f]].concat());
            let good = std::fs::read(&f).unwrap();
            let bad = ff.path(&format!("bad-{name}"));
            let (mut opened, mut pictures) = (0, 0);
            for round in 0..rounds {
                let mut b = good.clone();
                if round % 4 == 3 {
                    b.truncate(rand(good.len()));
                }
                for _ in 0..1 + round % 24 {
                    // The beginning and the end more often than chance would hit them.
                    let at = match rand(4) {
                        0 | 1 => rand(b.len().min(3000)),
                        2 => b.len().saturating_sub(1 + rand(b.len().min(2000))),
                        _ => rand(b.len()),
                    };
                    if let Some(x) = b.get_mut(at) {
                        *x = if rand(3) == 0 { [0, 0xFF][rand(2)] } else { rand(256) as u8 };
                    }
                }
                std::fs::write(&bad, &b).unwrap();
                let path = std::path::Path::new(&bad);
                let began = std::time::Instant::now();
                let _ = crate::demux::es::video_start(path);
                super::lacking::without("vp8,vp9,av1,hevc", || {
                    let Ok(mut r) = Reader::open(path, true, true) else { return };
                    opened += 1;
                    let mut n = 0;
                    while let Ok(Some(_)) = r.next_picture() {
                        n += 1;
                        assert!(n < 5000, "{name} {round}");
                    }
                    pictures += n;
                    let _ = r.seek(0.9);
                    let _ = r.next_picture();
                    let _ = r.next_sound();
                    drop(r);
                    let _ = crate::play::picture_at(path, 0.7, 64);
                });
                assert!(began.elapsed().as_secs() < 60, "{name} {round} took {:?}", began.elapsed());
            }
            eprintln!("{name}: {opened} of {rounds} opened, {pictures} pictures");
        }
    }

    /// MPEG program streams without sound, also short ones, which Windows alone refuses: every
    /// picture to the last, in order, at FFmpeg's times.
    #[test]
    fn silent_mpeg_files_open() {
        let Some(ff) = ffmpeg() else { return };
        let size = 160 * 96;
        for (name, codec, more) in [("a.mpg", "mpeg1video", "0"), ("b.mpg", "mpeg2video", "2"), ("c.vob", "mpeg2video", "0")] {
            for secs in ["0.4", "4", "30"] {
                let f = ff.path(&format!("{secs}-{name}"));
                ff.run(&["-v", "error", "-f", "lavfi", "-i", &format!("testsrc2=size=160x96:rate=25:duration={secs}"), "-c:v", codec, "-bf", more, "-g", "12", "-pix_fmt", "yuv420p", "-b:v", "600k", &f]);
                let all = lumas(&ff, &f);
                let count = all.len() / size;
                let mut r = Reader::open(std::path::Path::new(&f), true, false).unwrap();
                let v = r.video.clone().unwrap();
                let mut got = 0;
                while let Some(p) = r.next_picture().unwrap() {
                    assert!((p.time - got as f64 / 25.0).abs() < 0.0021, "{name} {secs}: picture {got} at {}", p.time);
                    if got % 9 == 0 || got + 3 > count {
                        assert_eq!(which(&all, size, &luma(&v, &p)), got, "{name} {secs}");
                    }
                    got += 1;
                }
                assert_eq!(got, count, "{name} of {secs} s");
            }
        }
    }

    /// After a seek in an MPEG stream whose key frames are far apart, the pictures from the
    /// asked time on are whole, and the right ones.
    #[test]
    fn seeks_land_before_a_key_frame() {
        let Some(ff) = ffmpeg() else { return };
        let size = 160 * 96;
        for (name, codec, sound) in [("a.mpg", "mpeg2video", true), ("b.mpg", "mpeg1video", false), ("c.ts", "mpeg2video", true), ("d.ts", "libx264", true), ("e.ts", "libx264", false), ("f.vob", "mpeg2video", false)] {
            let f = ff.path(name);
            let sine: &[&str] = if sound { &["-f", "lavfi", "-i", "sine=sample_rate=48000:duration=20"] } else { &[] };
            ff.run(&[&["-v", "error", "-f", "lavfi", "-i", "testsrc2=size=160x96:rate=25:duration=20"], sine, &["-c:v", codec, "-g", "150", "-keyint_min", "150", "-sc_threshold", "1000000000", "-bf", "0", "-pix_fmt", "yuv420p", &f]].concat());
            let all = lumas(&ff, &f);
            let (_, times) = if sound { reference(&ff, &f) } else { (Vec::new(), (0..all.len() / size).map(|i| i as f64 / 25.0).collect()) };
            let mut r = Reader::open(std::path::Path::new(&f), true, false).unwrap();
            for at in [5.5, 11.9, 12.1, 3.0, 17.4, 8.0] {
                r.seek(at).unwrap();
                let first = r.next_picture().unwrap().unwrap();
                assert!(first.time <= at, "{name}: landed at {} for {at}", first.time);
                let mut seen = 0;
                let mut next = Some(first);
                while let Some(p) = next
                    && seen < 5
                {
                    if p.time >= at {
                        let l = luma(r.video.as_ref().unwrap(), &p);
                        let k = which(&all, size, &l);
                        let far = all[k * size..][..size].iter().zip(&l).map(|(a, b)| a.abs_diff(*b) as u64).sum::<u64>() as f64 / size as f64;
                        assert!(far < 1.5, "{name} at {}: {far} from picture {k}", p.time);
                        assert!((p.time - times[k]).abs() < 0.0021, "{name}: picture {k} at {}", p.time);
                        seen += 1;
                    }
                    next = r.next_picture().unwrap();
                }
                assert_eq!(seen, 5, "{name} {at}");
            }
        }
    }

    /// In the containers the system reads, each picture has FFmpeg's time, also after seeks,
    /// which land at or before the asked time.
    #[test]
    fn times_are_ffmpegs_in_the_systems_containers() {
        let Some(ff) = ffmpeg() else { return };
        for (name, codecs) in [
            ("a.ts", ["-c:v", "libx264", "-c:a", "aac"]),
            ("b.ts", ["-c:v", "mpeg2video", "-c:a", "mp2"]),
            ("c.mpg", ["-c:v", "mpeg2video", "-c:a", "mp2"]),
            ("d.mpg", ["-c:v", "mpeg1video", "-c:a", "mp2"]),
            ("e.avi", ["-c:v", "mjpeg", "-c:a", "libmp3lame"]),
            ("f.avi", ["-c:v", "mpeg4", "-c:a", "libmp3lame"]),
            ("i.avi", ["-c:v", "mpeg4", "-c:a", "ac3"]),
            ("g.flv", ["-c:v", "libx264", "-c:a", "aac"]),
            #[cfg(windows)]
            ("h.wmv", ["-c:v", "wmv2", "-c:a", "wmav2"]),
        ] {
            let f = ff.path(name);
            ff.run(&[&["-v", "error", "-f", "lavfi", "-i", "testsrc2=size=160x96:rate=25:duration=8", "-f", "lavfi", "-i", "sine=sample_rate=48000:duration=8"], &codecs[..], &["-g", "25", "-pix_fmt", "yuv420p", &f]].concat());
            let (want, times) = reference(&ff, &f);
            let size = 160 * 96;
            // (With the sound open too, as the player has it.)
            let mut r = Reader::open(std::path::Path::new(&f), true, true).unwrap();
            for at in [None, Some(3.3), Some(0.5), Some(6.1), Some(7.5), Some(0.0), Some(1.9), Some(4.7), Some(5.2)] {
                if let Some(at) = at {
                    r.seek(at).unwrap();
                }
                let (mut n, mut first) = (0, None::<f64>);
                while let Some(p) = r.next_picture().unwrap() {
                    let k = which(&want, size, &luma(r.video.as_ref().unwrap(), &p));
                    first.get_or_insert(p.time);
                    n += 1;
                    // After a seek the first pictures may lack those they build on.
                    if at.is_none_or(|at| p.time >= at) {
                        assert!((p.time - times[k]).abs() < 0.0021, "{name} from {at:?}: picture {k} at {:.4}, FFmpeg's {:.4}", p.time, times[k]);
                    }
                }
                let first = first.unwrap();
                eprintln!("{name} from {at:?}: {n} pictures from {first:.3}");
                assert!(n >= times.iter().filter(|t| **t >= first - 0.01).count(), "{name} from {at:?}: {n} pictures from {first}");
                assert!(first <= at.unwrap_or(0.0).max(times[0]) + 0.0021, "{name} from {at:?}: landed at {first}");
            }
            let d = r.duration.unwrap();
            assert!((d - 8.0).abs() < 0.15, "{name}: {d} s");
            // A thumbnail from after the last key frame, up to the last picture.
            for at in [7.1, 7.6, 7.9, 7.95] {
                assert!(crate::play::picture_at(std::path::Path::new(&f), at, 64).unwrap().is_some(), "{name}: no picture at {at}");
            }
        }
    }

    /// H.264 with B-frames in an AVI: a picture and a tone that begin together in the source still
    /// do. (FFmpeg gives the pictures the times they are stored at, which is as many pictures too
    /// late as the decoder holds back: 80 ms here.)
    #[test]
    fn b_frames_in_avi_are_with_the_sound() {
        let Some(ff) = ffmpeg() else { return };
        for bf in ["0", "2", "3"] {
            let f = ff.path("a.avi");
            let white = "color=black:size=160x96:rate=25:duration=4,geq=lum='if(gte(T,2),235,16)':cb=128:cr=128";
            ff.run(&["-v", "error", "-f", "lavfi", "-i", white, "-f", "lavfi", "-i", "aevalsrc='if(gte(t,2),0.5*sin(6000*t),0)':s=48000:d=4", "-c:v", "libx264", "-bf", bf, "-g", "25", "-pix_fmt", "yuv420p", "-c:a", "pcm_s16le", &f]);
            let mut r = Reader::open(std::path::Path::new(&f), true, true).unwrap();
            for at in [None, Some(1.5), Some(0.0)] {
                if let Some(at) = at {
                    r.seek(at).unwrap();
                }
                let (mut seen, mut heard, mut last) = (None, None, None::<f64>);
                while let Some(p) = r.next_picture().unwrap() {
                    assert!(last.is_none_or(|l| (p.time - l - 0.04).abs() < 0.0021), "{bf} B-frames from {at:?}: {} after {last:?}", p.time);
                    last = Some(p.time);
                    if luma(r.video.as_ref().unwrap(), &p)[0] > 128 {
                        seen.get_or_insert(p.time);
                    }
                }
                while let Some((s, t)) = r.next_sound().unwrap() {
                    if let Some(i) = s.iter().position(|x| x.abs() > 0.1) {
                        heard.get_or_insert(t + i as f64 / 48000.0);
                    }
                }
                assert!((last.unwrap() - 3.96).abs() < 0.0021, "{last:?}");
                let (seen, heard) = (seen.unwrap(), heard.unwrap());
                assert!((seen - 2.0).abs() < 0.0021 && (heard - 2.0).abs() < 0.0021, "{bf} B-frames from {at:?}: seen at {seen}, heard at {heard}");
            }
        }
    }

    /// Every sound in every container plays where FFmpeg has it, from the start to the end and
    /// after seeks: to the sample, or as near as the container's times are.
    #[test]
    fn sound_is_where_ffmpeg_has_it() {
        let Some(ff) = ffmpeg() else { return };
        let mut bad = Vec::new();
        for (name, codec) in [
            ("a.mkv", "libmp3lame"),
            ("b.mp4", "libmp3lame"),
            ("c.avi", "libmp3lame"),
            ("d.ts", "libmp3lame"),
            ("e.ts", "mp2"),
            ("f.mpg", "mp2"),
            ("g.mp3", "libmp3lame"),
            ("h.mkv", "mp2"),
            ("i.avi", "mp2"),
            ("j.webm", "libvorbis"),
            ("k.mkv", "flac"),
            ("l.avi", "ac3"),
            ("m.mkv", "libvorbis"),
            ("n.ogg", "libvorbis"),
            ("o.flac", "flac"),
            ("p.wav", "pcm_s16le"),
            ("q.avi", "pcm_s16le"),
            ("r.mp2", "mp2"),
            ("s.mov", "pcm_s16be"),
            ("w.opus", "libopus"),
            ("x.mp4", "flac"),
            ("y.webm", "libopus"),
            #[cfg(windows)]
            ("t.wma", "wmav2"),
            #[cfg(windows)]
            ("u.wmv", "wmav2"),
            ("v.flv", "libmp3lame"),
        ] {
            let f = ff.path(name);
            let video: &[&str] = match name.split('.').nth(1).unwrap() {
                "mp3" | "ogg" | "opus" | "flac" | "wav" | "mp2" | "wma" => &["-vn"],
                "webm" => &["-c:v", "libvpx"],
                "mpg" => &["-c:v", "mpeg2video"],
                "wmv" => &["-c:v", "wmv2"],
                _ => &["-c:v", "libx264", "-bf", "0"],
            };
            ff.run(&[&["-v", "error", "-f", "lavfi", "-i", "testsrc2=size=160x96:rate=25:duration=3", "-f", "lavfi", "-i", "aevalsrc=0.4*sin(2*PI*(300*t+200*t*t)):s=48000:d=3", "-pix_fmt", "yuv420p"][..], video, &["-c:a", codec, "-b:a", "128k", &f]].concat());
            let want: Vec<f32> = ff.run(&["-v", "error", "-i", &f, "-vn", "-f", "f32le", "-"]).as_chunks::<4>().0.iter().map(|c| f32::from_le_bytes(*c)).collect();
            // With the pictures, which say where the file starts.
            let crc = ff.run(&["-v", "error", "-i", &f, "-map", "0", "-f", "framecrc", "-"]);
            let sound = if video[0] == "-vn" { "0," } else { "1," };
            let start = String::from_utf8(crc).unwrap().lines().find_map(|l| l.strip_prefix(sound)?.split(',').nth(1)?.trim().parse::<f64>().ok()).unwrap() / 48000.0;
            let mut r = match Reader::open(std::path::Path::new(&f), false, true) {
                Ok(r) => r,
                Err(e) => {
                    bad.push(format!("{name}: {e:#}"));
                    continue;
                }
            };
            for at in [None, Some(1.5), Some(0.3), Some(2.6), Some(0.0)] {
                if let Some(at) = at {
                    r.seek(at).unwrap();
                }
                let (mut got, mut first, mut next) = (Vec::new(), None, 0.0);
                let mut jump = 0.0f64;
                while let Some((s, t)) = r.next_sound().unwrap() {
                    first.get_or_insert(t);
                    let a = r.audio.as_ref().unwrap();
                    if !got.is_empty() {
                        jump = jump.max((t - next).abs());
                    }
                    next = t + s.len() as f64 / a.channels as f64 / a.sample_rate as f64;
                    got.extend(s.chunks_exact(a.channels as usize).map(|c| c[0]));
                }
                let first = first.unwrap_or(99.0);
                // The sound 0.1 s after the first that is wanted (decoders need a little before).
                let i = ((at.unwrap_or(0.0).max(first) + 0.1 - start) * 48000.0).round() as usize;
                let here = ((start - first) * 48000.0).round() as i64 + i as i64;
                let far = |lag: i64| {
                    let from = usize::try_from(here + lag).ok()?;
                    Some(got.get(from..from + 4000)?.iter().zip(want.get(i..i + 4000)?).map(|(a, b)| (a - b).powi(2) as f64).sum::<f64>())
                };
                let place = (-4000i64..=4000).filter_map(|l| far(l).map(|e| (e, l))).min_by(|a, b| a.0.total_cmp(&b.0));
                let end = (next - start) * 48000.0 - want.len() as f64;
                let text = format!("{name} ({codec}) from {at:?}: {} samples from {first:.4} (FFmpeg {} from {start:.4}), place {place:?}, end {end:.0}, jumps {jump:.4}", got.len(), want.len());
                eprintln!("{text}");
                // Windows' reader rounds the times of WMA to milliseconds; its decoder keeps the
                // last block, where FFmpeg's leaves out the first. And it starts AVI's PCM 2 ms in.
                let (apart, least) = match name.split('.').nth(1) {
                    Some("wma" | "wmv") => (48, -2112.0),
                    // FFmpeg too takes the first packet's time after a seek, which is in ms.
                    Some("mkv" | "webm") => (24, -24.0),
                    _ => (1, -1.0),
                };
                let late = if cfg!(windows) && name == "q.avi" { 0.0021 } else { 0.001 };
                if place.is_none_or(|p| p.1.abs() > apart || p.0 > 0.01) || !(least..=apart as f64).contains(&end) || first > at.unwrap_or(0.0).max(start) + late || jump > 0.002 {
                    bad.push(text);
                }
            }
        }
        assert!(bad.is_empty(), "\n{}", bad.join("\n"));
    }

    /// Clips of a picture or a few, and with key frames close together, give every picture.
    #[test]
    fn short_clips_give_every_picture() {
        let Some(ff) = ffmpeg() else { return };
        for kind in ["mp4", "mkv", "ts", "avi"] {
            for (n, gap) in [("1", "25"), ("2", "25"), ("3", "25"), ("5", "1"), ("12", "4"), ("13", "4")] {
                let f = ff.path(&format!("{n}.{kind}"));
                let more: &[&str] = if kind == "avi" { &["-bf", "0"] } else { &[] };
                ff.run(&[&["-v", "error", "-f", "lavfi", "-i", "testsrc2=size=160x96:rate=25", "-frames:v", n, "-c:v", "libx264", "-g", gap, "-pix_fmt", "yuv420p"][..], more, for_openh264(), &[&f]].concat());
                let (want, times) = reference(&ff, &f);
                let mut r = Reader::open(std::path::Path::new(&f), true, false).unwrap();
                let mut got = Vec::new();
                while let Some(p) = r.next_picture().unwrap() {
                    got.push((p.time, luma(r.video.as_ref().unwrap(), &p)));
                }
                assert_eq!(got.len().to_string(), n, "{n}.{kind}");
                for (i, (t, l)) in got.iter().enumerate() {
                    assert!((t - times[i]).abs() < 0.0021 && want[i * 160 * 96..][..160 * 96] == l[..], "{n}.{kind}: picture {i} at {t}, FFmpeg's {:?}", times);
                }
            }
        }
    }

    /// From every place of a file with open groups of pictures (the first ones of each need the
    /// group before) the right pictures come, at the right times.
    #[test]
    fn every_place_in_an_open_group_is_found() {
        let Some(ff) = ffmpeg() else { return };
        let mut bad = Vec::new();
        for kind in ["mkv", "mp4", "mov", "ts", "flv"] {
            for (bf, gap) in [("1", "12"), ("3", "12"), ("3", "24")] {
                let f = ff.path(&format!("open-{bf}-{gap}.{kind}"));
                ff.run(&["-v", "error", "-f", "lavfi", "-i", "testsrc2=size=160x96:rate=25:duration=3", "-c:v", "libx264", "-preset", "veryfast", "-bf", bf, "-g", gap, "-x264-params", "open-gop=1", "-pix_fmt", "yuv420p", &f]);
                let (want, size) = (lumas(&ff, &f), 160 * 96);
                let mut r = Reader::open(std::path::Path::new(&f), true, false).unwrap();
                for n in 0..75 {
                    let at = n as f64 * 0.04;
                    r.seek(at).unwrap();
                    for k in n..(n + 4).min(75) {
                        let p = loop {
                            match r.next_picture().unwrap() {
                                Some(p) if k == n && p.time < at - 0.0011 => {}
                                p => break p,
                            }
                        };
                        let got = p.map(|p| (p.time, which(&want, size, &luma(r.video.as_ref().unwrap(), &p))));
                        if !got.as_ref().is_some_and(|g| (g.0 - k as f64 * 0.04).abs() < 0.0011 && format!("{:?}", g.1) == format!("{:?}", which(&want, size, &want[k * size..][..size]))) {
                            bad.push(format!("{f} from {at:.2}: picture {k} is {got:?}"));
                            break;
                        }
                    }
                }
            }
        }
        assert!(bad.is_empty(), "{} wrong:\n{}", bad.len(), bad.join("\n"));
    }

    /// Every part of an edit list is played, in order, as FFmpeg plays it.
    #[test]
    fn edit_lists_of_several_parts_play_like_ffmpeg() {
        let Some(ff) = ffmpeg() else { return };
        for (name, bf, edits) in [
            ("a.mp4", "0", &[(1.0, 2.0), (0.52, 4.0)][..]),
            ("b.mp4", "2", &[(1.0, 2.08), (0.52, 4.08), (0.8, 5.0)]),
            ("c.mp4", "2", &[(1.0, 3.0), (1.2, 0.5), (0.4, 3.2)]),
        ] {
            let f = ff.path(name);
            ff.run(&[&["-v", "error", "-f", "lavfi", "-i", "testsrc2=size=160x96:rate=25:duration=6", "-f", "lavfi", "-i", "sine=sample_rate=48000:duration=3", "-c:v", "libx264", "-bf", bf, "-g", "25", "-pix_fmt", "yuv420p", "-c:a", "aac"][..], for_openh264(), &[&f]].concat());
            edited(&f, edits);
            let (want, times) = reference(&ff, &f);
            let mut r = Reader::open(std::path::Path::new(&f), true, true).unwrap();
            let size = 160 * 96;
            for at in [0.0, 1.3, 0.2] {
                if at > 0.0 {
                    r.seek(at).unwrap();
                }
                let (mut got, mut n) = (Vec::new(), 0);
                while let Some(p) = r.next_picture().unwrap() {
                    let l = luma(r.video.as_ref().unwrap(), &p);
                    if p.time < at {
                        continue;
                    }
                    got.push(p.time);
                    let k = times.iter().position(|t| (t - p.time).abs() < 0.002).unwrap_or_else(|| panic!("{name} from {at}: a picture at {:.4}, FFmpeg's at {times:?}", p.time));
                    assert!(want[k * size..][..size] == l, "{name} from {at}: the picture at {:.3} is another (like {})", p.time, which(&want, size, &l));
                    n += 1;
                }
                eprintln!("{name} from {at}: {n} pictures");
                assert_eq!(n, times.iter().filter(|t| **t >= at - 1e-4).count(), "{name} from {at}: at {got:?}, FFmpeg's {times:?}");
            }
        }
    }

    /// Cut files (see [`crate::convert::tests::cuts`]) give FFmpeg's pictures at FFmpeg's times,
    /// from the start and after seeks: none that the cut hides, and none less.
    #[test]
    fn cut_files_show_what_ffmpeg_shows() {
        let Some(ff) = ffmpeg() else { return };
        let (mut bad, size) = (Vec::new(), 160 * 96);
        let mut open_gops = 0;
        for source in crate::convert::tests::edit_sources(&ff) {
            for f in crate::convert::tests::cuts(&ff, &source) {
                let name = std::path::Path::new(&f).file_name().unwrap().to_string_lossy().into_owned();
                let mut r = Reader::open(std::path::Path::new(&f), true, false).unwrap();
                let start = crate::convert::container_start(std::path::Path::new(&f)) as f64 / 1e6;
                let mut whole: Vec<(f64, Vec<u8>)> = Vec::new();
                for asked in [0.0, 1.1, 0.22, 0.3, 0.46, 0.5, 1.42] {
                    // FFmpeg counts -ss from where the file starts.
                    let at = if asked > 0.0 { asked + start } else { 0.0 };
                    if at > 0.0 {
                        r.seek(at).unwrap();
                    }
                    let (mut got, mut now) = (Vec::new(), 0.0f64);
                    while let Some(p) = r.next_picture().unwrap() {
                        if p.time < 0.0 {
                            bad.push(format!("{name} from {at}: a picture at {}", p.time));
                        }
                        // Where an edit list goes back in time, FFmpeg's output stands still.
                        now = now.max(p.time);
                        if now >= at - 1e-4 {
                            got.push((now, luma(r.video.as_ref().unwrap(), &p)));
                        }
                    }
                    // Where pictures count on from one clip or part to the next, FFmpeg loses some:
                    // these are the original's.
                    if let Some(pictures) = crate::convert::tests::wanted_of_open_gops(&name) {
                        let original = lumas(&ff, &source);
                        if asked == 0.0 {
                            open_gops += 1;
                            let right = got.len() == pictures.len() && got.iter().zip(&pictures).all(|((_, l), n)| *l == original[n * size..][..size]);
                            if !right {
                                bad.push(format!("{name}: {} pictures, {} wanted, {:?}", got.len(), pictures.len(), got.iter().map(|(_, l)| which(&original, size, l)).collect::<Vec<_>>()));
                            }
                        } else if got.is_empty() || !got.iter().rev().zip(whole.iter().rev()).all(|(a, b)| a == b) {
                            bad.push(format!("{name} from {at}: not the pictures of the whole"));
                        }
                        if asked == 0.0 {
                            whole = got;
                        }
                        continue;
                    }
                    // The file's own times, not counted from where it starts.
                    let from_at = asked.to_string();
                    let theirs = |from: &[&str]| -> Vec<(f64, Vec<u8>)> {
                        let read = |out: &[&str]| ff.run(&[&["-v", "error", "-copyts"][..], from, &["-i", &f, "-map", "0:v", "-fps_mode", "passthrough", "-enc_time_base:v", "1:10000"], out].concat());
                        let pictures = read(&["-pix_fmt", "yuv420p", "-f", "rawvideo", "-"]);
                        let times: Vec<f64> = String::from_utf8_lossy(&read(&["-f", "framecrc", "-"])).lines().filter_map(|l| l.strip_prefix("0,")).map(|l| l.split(',').nth(1).unwrap().trim().parse::<f64>().unwrap() / 10000.0).collect();
                        assert_eq!(pictures.len(), times.len() * size * 3 / 2, "{name}");
                        times.into_iter().zip(pictures.chunks_exact(size * 3 / 2).map(|p| p[..size].to_vec())).collect()
                    };
                    let want = if asked > 0.0 { theirs(&["-ss", &from_at]) } else { theirs(&[]) };
                    // FFmpeg's decoder sets the times of a joined H.264 file right once they went
                    // back (see `demux::shown`, for what is made of them): by up to one picture here.
                    let near = if name.contains("h264") && name.contains("joined") { 0.0405 } else { 0.0005 };
                    let same = |want: &[(f64, Vec<u8>)]| got.len() == want.len() && got.iter().zip(want).all(|(a, b)| (a.0 - b.0).abs() < near && a.1 == b.1);
                    if asked == 0.0 {
                        whole = want.clone();
                    }
                    // After a seek FFmpeg may leave out HEVC pictures just after the asked time,
                    // those before the key frame it lands on: they are there when read from the start.
                    let all: Vec<_> = whole.iter().filter(|w| w.0 >= at - 1e-4).cloned().collect();
                    if !same(&want) && !(name.starts_with("hevcg12") && same(&all)) {
                        let first = got.iter().zip(&want).position(|(a, b)| (a.0 - b.0).abs() >= near || a.1 != b.1).unwrap_or(got.len().min(want.len()));
                        bad.push(format!("{name} from {at}: {} pictures, FFmpeg's {}, from number {first} at {:?}, FFmpeg's at {:?}", got.len(), want.len(), got.get(first).map(|g| g.0), want.get(first).map(|g| g.0)));
                    }
                }
            }
        }
        assert_eq!(open_gops, 2);
        assert!(bad.is_empty(), "{} differ:\n{}", bad.len(), bad.join("\n"));
    }

    #[test]
    fn trims_like_ffmpeg() {
        // AAC in MP4: first packet at -1024 samples, 4 packets, 100 samples of padding.
        let mut t = AudioTrim::new(48000, 1, None, 0, false);
        for i in 0..4 {
            t.on_packet((i as f64 - 1.0) * 1024.0 / 48000.0, 1024, if i == 3 { 100 } else { 0 });
        }
        let mut n = 0;
        let mut first = None;
        for _ in 0..4 {
            if let Some((s, time)) = t.apply(vec![0.0; 1024]) {
                first.get_or_insert(time);
                n += s.len();
            }
        }
        assert_eq!(n, 3 * 1024 - 100);
        assert_eq!(first, Some(0.0));
        assert!(t.done());
        // The same through a decoder one frame late: it gives 3 blocks for 4 packets.
        let mut t = AudioTrim::new(48000, 1, None, 1, false);
        for i in 0..4 {
            t.on_packet((i as f64 - 1.0) * 1024.0 / 48000.0, 1024, if i == 3 { 100 } else { 0 });
        }
        let mut n = 0;
        for _ in 0..3 {
            if let Some((s, time)) = t.apply(vec![0.0; 1024]) {
                if n == 0 {
                    assert_eq!(time, 0.0);
                }
                n += s.len();
            }
        }
        assert_eq!(n, 3 * 1024 - 100);
        // Opus in Matroska: 312 of pre-skip, first packet at -7 ms (rounded).
        let mut t = AudioTrim::new(48000, 2, Some(312), 0, true);
        t.on_packet(-0.007, 960, 0);
        t.on_packet(0.013, 960, 600);
        let a = t.apply(vec![0.0; 960 * 2]).unwrap();
        assert_eq!((a.0.len(), a.1), ((960 - 312) * 2, 0.0));
        let b = t.apply(vec![0.0; 960 * 2]).unwrap();
        assert_eq!(b.0.len(), (960 - 600) * 2);
        assert!(t.done());
    }
}
