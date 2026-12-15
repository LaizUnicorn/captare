//! Decoding video and sound files with the system's own decoders: Media Foundation on
//! Windows, GStreamer on Linux. Pictures come out as NV12 and sound as interleaved f32, with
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

#[derive(Debug, Clone, PartialEq)]
pub struct AudioInfo {
    pub sample_rate: u32,
    pub channels: u16,
    /// The channels' positions as FFmpeg's decoder reports them (`AV_CH_*` bits in the order
    /// of the samples); 0 when unknown (FFmpeg's default layout for the count).
    pub channel_mask: u64,
    pub codec: String,
}

/// One decoded picture: NV12, `stride` bytes per row, `coded_height` rows of Y then the
/// interleaved UV rows.
pub struct Nv12Picture {
    pub data: Vec<u8>,
    /// Seconds from the start of the file.
    pub time: f64,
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
        write!(f, "this computer can't decode its video ({})", self.codec)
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
        write!(f, "this computer can't decode its sound ({})", self.codec)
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

/// The codec of the first video track of `path`, when it has one and our demuxers read it.
pub(crate) fn video_codec(path: &std::path::Path) -> Option<String> {
    let d = crate::demux::any::Demuxer::open(path).ok().flatten()?;
    let t = d.tracks().iter().find(|t| t.is_video())?;
    let tag = t.codec_tag.trim();
    Some(if t.codec == crate::types::Codec::Other && !tag.is_empty() { tag.to_string() } else { t.codec.name().to_string() })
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

    /// Whether this computer decodes the HEVC file `path` (Windows needs the Store's extension
    /// for it). Where it doesn't, the caller tests that Captare says so, and not the pictures.
    pub fn hevc(path: &std::path::Path) -> bool {
        match super::Reader::open(path, true, false).and_then(|mut r| r.next_picture()) {
            Ok(p) => p.is_some(),
            Err(e) if e.downcast_ref::<super::UndecodableVideo>().is_some_and(|u| u.codec == "hevc") => {
                use std::io::Write;
                // Past the test harness, which keeps what passing tests print.
                let _ = writeln!(std::io::stderr(), "HEVC NOT COVERED: this computer has no decoder for {}", path.display());
                false
            }
            Err(e) => panic!("{}: {e:#}", path.display()),
        }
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
pub fn audio_output_probed(path: &std::path::Path, track: usize) -> anyhow::Result<(u32, u16, u64)> {
    let mut demux = crate::demux::any::Demuxer::open_known(path)?;
    let t = demux.tracks().get(track).ok_or_else(|| anyhow::anyhow!("no track {track}"))?.clone();
    let (rate, channels) = audio_output(&t);
    let signalled = (rate, channels, 0);
    match t.codec {
        crate::types::Codec::Aac => {}
        // libopusdec.c: Vorbis layouts up to 8 channels
        crate::types::Codec::Opus => return Ok((rate, channels, crate::audio::resample::ch::vorbis_layout(channels as usize))),
        _ => return Ok(signalled),
    }
    // the first packets that give audio (as FFmpeg probes: a packet that gives none, such as
    // an error, leaves the format as signalled)
    let mut tried = 0;
    while let Some((pkt, _)) = demux.next()? {
        if pkt.track != track {
            continue;
        }
        let mut d = aac_decoder(&t)?;
        if d.decode(&pkt.data).is_ok_and(|s| !s.is_empty()) {
            return Ok((d.sample_rate(), d.channels(), d.channel_mask()));
        }
        tried += 1;
        if tried == 8 {
            break;
        }
    }
    Ok(signalled)
}

/// Captare's AAC decoder for a track: from its AudioSpecificConfig, else (none in the
/// container) from its rate and channel count, as FFmpeg does.
pub fn aac_decoder(t: &crate::types::Track) -> anyhow::Result<crate::audio::aac::dec::AacDecoder> {
    use crate::audio::aac::dec::AacDecoder;
    let crate::types::TrackKind::Audio { sample_rate, channels } = t.kind else { anyhow::bail!("not a sound track") };
    if t.extradata.is_empty() { AacDecoder::from_params(sample_rate, channels) } else { AacDecoder::new(&t.extradata) }
}

/// Samples per channel in one audio packet, as FFmpeg's decoders give them.
pub fn packet_samples(track: &crate::types::Track, pkt: &crate::types::Packet, matroska: bool) -> u64 {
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
        // Matroska times are in milliseconds: the frame length is exact, the duration not.
        Codec::Aac if matroska || pkt.duration <= 0 => crate::audio::asc::frame_size(&track.extradata).unwrap_or(1024) as u64,
        Codec::Mp3 if matroska || pkt.duration <= 0 => {
            if rate >= 32000 {
                1152
            } else {
                576
            }
        }
        _ => from_duration(),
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
    /// Packets the decoder swallows before its first output (faad: one), whose samples are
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
}

impl AudioTrim {
    /// `skip`: the start delay in samples when the container gives it (Matroska), else
    /// `None` to take the samples before time 0 from the first packet. `snap`: times are
    /// rounded to milliseconds (Matroska), so a start within 1.5 ms of 0 is 0.
    pub fn new(rate: u32, channels: u16, skip: Option<u64>, decoder_delay: u32, snap: bool) -> AudioTrim {
        AudioTrim { rate: rate as f64, channels: channels.max(1) as usize, skip, delay: decoder_delay, snap, skip_total: None, base: None, pushed: 0, cap: None, out: 0, initial: (skip, decoder_delay) }
    }

    /// After seeking: from the start everything applies again; elsewhere no start delay.
    pub fn restart(&mut self, at_start: bool) {
        let (skip, delay) = self.initial;
        *self = AudioTrim { skip: if at_start { skip } else { Some(0) }, delay, skip_total: None, base: None, pushed: 0, cap: None, out: 0, ..self.clone() };
    }

    /// A packet of `samples` at `time` seconds went into the decoder, `discard` samples of it
    /// not to be played (the last packet).
    pub fn on_packet(&mut self, time: f64, samples: u64, discard: u32) {
        let skip = *self.skip.get_or_insert_with(|| if time < 0.0 { (-time * self.rate).round() as u64 } else { 0 });
        if self.delay > 0 {
            self.delay -= 1;
            self.skip = Some(skip.saturating_sub(samples));
            // The swallowed packet's time moves the start along.
            return;
        }
        let skip = *self.skip_total.get_or_insert(skip);
        if self.base.is_none() {
            let b = time + skip as f64 / self.rate;
            self.base = Some(if self.snap && b.abs() < 0.0015 { 0.0 } else { b });
        }
        self.pushed += samples;
        if discard > 0 {
            self.cap = Some(self.pushed.saturating_sub(skip + discard as u64));
        }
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
        let t = self.base.unwrap_or(0.0) + self.out as f64 / self.rate;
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
    use crate::filter::reftool::ffmpeg;

    /// The visible luma of a picture.
    fn luma(v: &VideoInfo, p: &Nv12Picture) -> Vec<u8> {
        (0..v.height).flat_map(|r| &p.data[((r + v.offset_y) * v.stride + v.offset_x) as usize..][..v.width as usize]).copied().collect()
    }

    /// FFmpeg's pictures of a 160x96 file (their luma), one after the other, and their times,
    /// which count from the first of all streams.
    fn reference(ff: &crate::filter::reftool::RefFfmpeg, f: &str) -> (Vec<u8>, Vec<f64>) {
        let yuv = ff.run(&["-v", "error", "-i", f, "-fps_mode", "passthrough", "-f", "rawvideo", "-pix_fmt", "yuv420p", "-"]);
        let crc = ff.run(&["-v", "error", "-i", f, "-map", "0:v", "-map", "0:a", "-fps_mode", "passthrough", "-enc_time_base:v", "1:1000", "-f", "framecrc", "-"]);
        let times: Vec<f64> = String::from_utf8_lossy(&crc).lines().filter_map(|l| l.strip_prefix("0,")).map(|l| l.split(',').nth(1).unwrap().trim().parse::<f64>().unwrap() / 1000.0).collect();
        let pictures = yuv.chunks_exact(160 * 96 * 3 / 2).flat_map(|p| p[..160 * 96].iter().copied()).collect::<Vec<u8>>();
        assert_eq!(pictures.len(), times.len() * 160 * 96, "{f}");
        (pictures, times)
    }

    /// Which of `all` the picture is.
    fn which(all: &[u8], size: usize, luma: &[u8]) -> usize {
        let far = |f: &[u8]| f.iter().zip(luma).map(|(a, b)| a.abs_diff(*b) as u64).sum::<u64>();
        all.chunks_exact(size).enumerate().min_by_key(|(_, f)| far(f)).unwrap().0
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
            #[cfg(target_os = "linux")] // Windows doesn't read FLV
            ("g.flv", ["-c:v", "libx264", "-c:a", "aac"]),
            #[cfg(windows)]
            ("h.wmv", ["-c:v", "wmv2", "-c:a", "wmav2"]),
        ] {
            let f = ff.path(name);
            ff.run(&[&["-v", "error", "-f", "lavfi", "-i", "testsrc2=size=160x96:rate=25:duration=8", "-f", "lavfi", "-i", "sine=sample_rate=48000:duration=8"], &codecs[..], &["-g", "25", "-pix_fmt", "yuv420p", &f]].concat());
            let (want, times) = reference(&ff, &f);
            let size = 160 * 96;
            let mut r = Reader::open(std::path::Path::new(&f), true, false).unwrap();
            for at in [None, Some(3.3), Some(0.5), Some(6.1), Some(7.5), Some(0.0)] {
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
                        // Windows may land among pictures it gives one too late.
                        let off = if cfg!(windows) && at.is_some() && name.ends_with(".mpg") { 0.0421 } else { 0.0021 };
                        assert!((p.time - times[k]).abs() < off, "{name} from {at:?}: picture {k} at {:.4}, FFmpeg's {:.4}", p.time, times[k]);
                    }
                }
                let first = first.unwrap();
                eprintln!("{name} from {at:?}: {n} pictures from {first:.3}");
                // Windows loses the last pictures of MPEG-1 and 2.
                assert!(n + 2 >= times.iter().filter(|t| **t >= first - 0.01).count(), "{name} from {at:?}: {n} pictures from {first}");
                assert!(first <= at.unwrap_or(0.0).max(times[0]) + 0.0021, "{name} from {at:?}: landed at {first}");
            }
            let d = r.duration.unwrap();
            assert!((d - 8.0).abs() < 0.15, "{name}: {d} s");
        }
    }

    /// An MP4 whose video's edit list is `edits` (seconds it plays, seconds it starts at).
    fn edited(path: &str, edits: &[(f64, f64)]) {
        fn find(b: &[u8], from: usize, to: usize, kind: &[u8]) -> (usize, usize) {
            let mut i = from;
            while i < to {
                let n = u32::from_be_bytes(b[i..i + 4].try_into().unwrap()) as usize;
                if &b[i + 4..i + 8] == kind {
                    return (i, i + n);
                }
                i += n;
            }
            panic!("no {}", String::from_utf8_lossy(kind));
        }
        let mut b = std::fs::read(path).unwrap();
        let moov = find(&b, 0, b.len(), b"moov");
        assert_eq!(moov.1, b.len(), "moov is not at the end");
        let trak = find(&b, moov.0 + 8, moov.1, b"trak");
        let edts = find(&b, trak.0 + 8, trak.1, b"edts");
        let mdia = find(&b, trak.0 + 8, trak.1, b"mdia");
        let scale = |at: usize| u32::from_be_bytes(b[at..at + 4].try_into().unwrap()) as f64;
        let movie = scale(find(&b, moov.0 + 8, moov.1, b"mvhd").0 + 20);
        let media = scale(find(&b, mdia.0 + 8, mdia.1, b"mdhd").0 + 20);
        let mut e = Vec::new();
        for (secs, from) in edits {
            e.extend(((secs * movie).round() as u32).to_be_bytes());
            e.extend(((from * media).round() as i32).to_be_bytes());
            e.extend([0, 1, 0, 0]);
        }
        let mut list = ((e.len() + 24) as u32).to_be_bytes().to_vec();
        list.extend(b"edts");
        list.extend(((e.len() + 16) as u32).to_be_bytes());
        list.extend(b"elst");
        list.extend([0; 4]);
        list.extend((edits.len() as u32).to_be_bytes());
        list.extend(e);
        let more = list.len() as i64 - (edts.1 - edts.0) as i64;
        b.splice(edts.0..edts.1, list);
        for at in [moov.0, trak.0] {
            let n = u32::from_be_bytes(b[at..at + 4].try_into().unwrap()) as i64 + more;
            b[at..at + 4].copy_from_slice(&(n as u32).to_be_bytes());
        }
        std::fs::write(path, b).unwrap();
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
            ff.run(&["-v", "error", "-f", "lavfi", "-i", "testsrc2=size=160x96:rate=25:duration=6", "-f", "lavfi", "-i", "sine=sample_rate=48000:duration=3", "-c:v", "libx264", "-bf", bf, "-g", "25", "-pix_fmt", "yuv420p", "-c:a", "aac", &f]);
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
