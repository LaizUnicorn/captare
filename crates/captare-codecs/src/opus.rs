//! Opus with libopus, set up as FFmpeg's `-c:a libopus -b:a <rate>` sets it up
//! (libavcodec/libopusenc.c with its default options): application audio, VBR on
//! (unconstrained), 20 ms frames, complexity 10 (its compression_level default), packet loss
//! 0, no FEC/DTX, phase inversion on, mapping family 0 (1-2 channels) or 1 in the header for
//! 3-8 channels while encoding with the plain multistream API (FFmpeg's mapping_family -1).
//! The OpusHead it writes as extradata and the pts/duration/skip/discard values of its
//! AudioFrameQueue (initial_padding = the encoder's lookahead) are reproduced here.
//!
//! The decoder is libopusdec.c: 48 kHz float output, channels remapped from Vorbis order to
//! FFmpeg's order, the header's output gain applied by libopus.

use std::ffi::{CStr, c_char, c_int, c_uchar};

use anyhow::{Result, bail};

#[repr(C)]
struct RawEnc {
    _private: [u8; 0],
}

#[repr(C)]
struct RawDec {
    _private: [u8; 0],
}

unsafe extern "C" {
    fn copus_enc_open(
        sample_rate: i32,
        channels: c_int,
        streams: c_int,
        coupled: c_int,
        mapping: *const c_uchar,
        bitrate: i32,
        lookahead: *mut c_int,
        err: *mut c_char,
        errlen: c_int,
    ) -> *mut RawEnc;
    fn copus_enc_encode(enc: *mut RawEnc, pcm: *const f32, frame_size: c_int, out: *mut c_uchar, max: i32) -> c_int;
    fn copus_enc_close(enc: *mut RawEnc);
    fn copus_dec_open(channels: c_int, streams: c_int, coupled: c_int, mapping: *const c_uchar, gain: c_int, err: *mut c_char, errlen: c_int) -> *mut RawDec;
    fn copus_dec_decode(dec: *mut RawDec, data: *const c_uchar, len: i32, pcm: *mut f32, frame_size: c_int) -> c_int;
    fn copus_dec_reset(dec: *mut RawDec);
    fn copus_dec_close(dec: *mut RawDec);
    fn copus_strerror(err: c_int) -> *const c_char;
}

fn strerror(e: c_int) -> String {
    // SAFETY: opus_strerror returns a static NUL-terminated string for any value.
    unsafe { CStr::from_ptr(copus_strerror(e)) }.to_string_lossy().into_owned()
}

/// libopusenc.c's opus_coupled_streams.
const COUPLED_STREAMS: [u8; 8] = [0, 1, 1, 2, 2, 2, 2, 3];

/// libopusenc.c's opus_vorbis_channel_map: Opus internal to Vorbis order, written in the header.
const VORBIS_CHANNEL_MAP: [[u8; 8]; 8] = [
    [0, 0, 0, 0, 0, 0, 0, 0],
    [0, 1, 0, 0, 0, 0, 0, 0],
    [0, 2, 1, 0, 0, 0, 0, 0],
    [0, 1, 2, 3, 0, 0, 0, 0],
    [0, 4, 1, 2, 3, 0, 0, 0],
    [0, 4, 1, 2, 3, 5, 0, 0],
    [0, 4, 1, 2, 3, 5, 6, 0],
    [0, 6, 1, 2, 3, 4, 5, 7],
];

/// libopusenc.c's libavcodec_libopus_channel_map: FFmpeg order to libopus, given to libopus.
const LIBAVCODEC_LIBOPUS_CHANNEL_MAP: [[u8; 8]; 8] = [
    [0, 0, 0, 0, 0, 0, 0, 0],
    [0, 1, 0, 0, 0, 0, 0, 0],
    [0, 1, 2, 0, 0, 0, 0, 0],
    [0, 1, 2, 3, 0, 0, 0, 0],
    [0, 1, 3, 4, 2, 0, 0, 0],
    [0, 1, 4, 5, 2, 3, 0, 0],
    [0, 1, 5, 6, 2, 4, 3, 0],
    [0, 1, 6, 7, 4, 5, 2, 3],
];

/// libavcodec's ff_vorbis_channel_layout_offsets (used by libopusdec.c).
const VORBIS_LAYOUT_OFFSETS: [[u8; 8]; 8] = [
    [0, 0, 0, 0, 0, 0, 0, 0],
    [0, 1, 0, 0, 0, 0, 0, 0],
    [0, 2, 1, 0, 0, 0, 0, 0],
    [0, 1, 2, 3, 0, 0, 0, 0],
    [0, 2, 1, 3, 4, 0, 0, 0],
    [0, 2, 1, 5, 3, 4, 0, 0],
    [0, 2, 1, 6, 5, 3, 4, 0],
    [0, 2, 1, 7, 5, 6, 3, 4],
];

/// libopusenc.c's packet buffer: 120 ms packets of 6 frames of up to 1275 bytes plus the
/// largest header, per stream.
const MAX_PACKET_PER_STREAM: usize = 1275 * 6 + 7;

/// One encoded Opus packet with the timing FFmpeg gives it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Packet {
    pub data: Vec<u8>,
    /// In samples at the encoder's sample rate; the first packet starts at -initial_padding
    /// (FFmpeg's AudioFrameQueue shifts the input by it).
    pub pts: i64,
    /// Samples of real input this packet carries (shorter at the end).
    pub duration: u32,
    /// AV_PKT_DATA_SKIP_SAMPLES' first field: samples to skip at the start (the encoder
    /// delay, on the first packets only).
    pub skip_start: u32,
    /// AV_PKT_DATA_SKIP_SAMPLES' second field: padding samples to drop at the end (last
    /// packets; Matroska's DiscardPadding).
    pub discard_padding: u32,
}

pub struct Encoder {
    raw: *mut RawEnc,
    channels: usize,
    sample_rate: u32,
    /// Samples per channel in a packet (20 ms).
    frame_size: usize,
    /// FFmpeg's initial_padding: the encoder lookahead at the encoder's rate.
    lookahead: u32,
    head: Vec<u8>,
    streams: usize,
    /// Input not yet a whole frame, interleaved.
    pending: Vec<f32>,
    // AudioFrameQueue state.
    remaining_samples: i64,
    output_delay: i64,
    packets: i64,
    got_input: bool,
    flushed: bool,
}

// SAFETY: the libopus encoder is used from one thread at a time (&mut self).
unsafe impl Send for Encoder {}

impl Encoder {
    /// `bitrate` in bits per second (`-b:a`); `channels` 1-8, interleaved in FFmpeg's channel
    /// order; `sample_rate` one of libopusenc's (48000, 24000, 16000, 12000, 8000).
    pub fn new(sample_rate: u32, channels: u32, bitrate: u32) -> Result<Encoder> {
        if ![48000, 24000, 16000, 12000, 8000].contains(&sample_rate) {
            bail!("libopus: unsupported sample rate {sample_rate}");
        }
        if !(1..=8).contains(&channels) {
            bail!("Opus mapping family undefined for {channels} channels.");
        }
        let ch = channels as usize;
        // frame_duration 20 ms -> 960 at 48 kHz, scaled to the sample rate.
        let frame_size = 960 * sample_rate as usize / 48000;
        let mapping_family: u8 = if ch > 2 { 1 } else { 0 };
        let coupled = COUPLED_STREAMS[ch - 1] as usize;
        let streams = ch - coupled;
        if bitrate < 500 || bitrate as u64 > 256000 * ch as u64 {
            bail!("The bit rate {bitrate} bps is unsupported. Please choose a value between 500 and {}.", 256000 * ch);
        }
        let mut lookahead: c_int = 0;
        let mut err = [0 as c_char; 256];
        // SAFETY: the mapping has `channels` entries; out pointers are valid.
        let raw = unsafe {
            copus_enc_open(
                sample_rate as i32,
                ch as c_int,
                streams as c_int,
                coupled as c_int,
                LIBAVCODEC_LIBOPUS_CHANNEL_MAP[ch - 1].as_ptr(),
                bitrate as i32,
                &mut lookahead,
                err.as_mut_ptr(),
                err.len() as c_int,
            )
        };
        if raw.is_null() {
            // SAFETY: the shim wrote a NUL-terminated message.
            bail!("libopus: {}", unsafe { CStr::from_ptr(err.as_ptr()) }.to_string_lossy());
        }
        let lookahead = lookahead.max(0) as u32;
        // libopus_write_header().
        let mut head = Vec::with_capacity(19 + 2 + ch);
        head.extend_from_slice(b"OpusHead");
        head.push(1);
        head.push(ch as u8);
        head.extend_from_slice(&((lookahead as u64 * 48000 / sample_rate as u64) as u16).to_le_bytes());
        head.extend_from_slice(&sample_rate.to_le_bytes());
        head.extend_from_slice(&0u16.to_le_bytes());
        head.push(mapping_family);
        if mapping_family != 0 {
            head.push(streams as u8);
            head.push(coupled as u8);
            head.extend_from_slice(&VORBIS_CHANNEL_MAP[ch - 1][..ch]);
        }
        Ok(Encoder {
            raw,
            channels: ch,
            sample_rate,
            frame_size,
            lookahead,
            head,
            streams,
            pending: Vec::new(),
            remaining_samples: lookahead as i64,
            output_delay: lookahead as i64,
            packets: 0,
            got_input: false,
            flushed: false,
        })
    }

    /// The OpusHead (FFmpeg's extradata), for Ogg and WebM (CodecPrivate).
    pub fn head(&self) -> Vec<u8> {
        self.head.clone()
    }

    /// The pre-skip written in the header, in 48 kHz samples.
    pub fn pre_skip(&self) -> u32 {
        (self.lookahead as u64 * 48000 / self.sample_rate as u64) as u32
    }

    /// FFmpeg's initial_padding: the encoder delay at the encoder's sample rate.
    pub fn initial_padding(&self) -> u32 {
        self.lookahead
    }

    /// Samples per channel in each packet (20 ms).
    pub fn frame_size(&self) -> usize {
        self.frame_size
    }

    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    pub fn channels(&self) -> u32 {
        self.channels as u32
    }

    /// Encode interleaved float samples (any count); whole 20 ms frames come out as packets,
    /// the rest waits for more input or [`Encoder::flush`].
    pub fn encode(&mut self, samples: &[f32]) -> Result<Vec<Packet>> {
        if self.flushed {
            bail!("libopus: encode after flush");
        }
        if !samples.len().is_multiple_of(self.channels) {
            bail!("libopus: {} samples is not a whole number of {}-channel frames", samples.len(), self.channels);
        }
        self.pending.extend_from_slice(samples);
        let whole = self.frame_size * self.channels;
        let mut out = Vec::new();
        while self.pending.len() >= whole {
            let frame = self.pending[..whole].to_vec();
            out.push(self.encode_frame(&frame, self.frame_size)?);
            self.pending.drain(..whole);
        }
        Ok(out)
    }

    /// The rest: a last short frame (zero-padded, as FFmpeg's encoder with
    /// AV_CODEC_CAP_SMALL_LAST_FRAME does) and the silent frames that drain the lookahead.
    pub fn flush(&mut self) -> Result<Vec<Packet>> {
        if self.flushed {
            return Ok(Vec::new());
        }
        self.flushed = true;
        let mut out = Vec::new();
        if !self.pending.is_empty() {
            let n = self.pending.len() / self.channels;
            let mut frame = std::mem::take(&mut self.pending);
            frame.resize(self.frame_size * self.channels, 0.0);
            out.push(self.encode_frame(&frame, n)?);
        }
        // libopus_encode(frame == NULL) until the queue holds no samples.
        let silence = vec![0f32; self.frame_size * self.channels];
        while self.got_input && self.remaining_samples > 0 {
            out.push(self.encode_packet(&silence)?);
        }
        Ok(out)
    }

    /// One input frame of `nb_samples` real samples (`frame` is a whole, padded frame).
    fn encode_frame(&mut self, frame: &[f32], nb_samples: usize) -> Result<Packet> {
        // ff_af_queue_add before encoding (encode_packet reads remaining_samples/got_input); roll back on error.
        let (prev_rem, prev_got) = (self.remaining_samples, self.got_input);
        self.remaining_samples += nb_samples as i64;
        self.got_input = true;
        match self.encode_packet(frame) {
            Ok(pkt) => Ok(pkt),
            Err(e) => {
                self.remaining_samples = prev_rem;
                self.got_input = prev_got;
                Err(e)
            }
        }
    }

    fn encode_packet(&mut self, frame: &[f32]) -> Result<Packet> {
        let mut buf = vec![0u8; MAX_PACKET_PER_STREAM * self.streams];
        // SAFETY: `frame` holds frame_size * channels samples; `buf` has the length given.
        let n = unsafe { copus_enc_encode(self.raw, frame.as_ptr(), self.frame_size as c_int, buf.as_mut_ptr(), buf.len() as i32) };
        if n < 0 {
            bail!("Error encoding frame: {}", strerror(n));
        }
        buf.truncate(n as usize);
        // ff_af_queue_remove(frame_size): with contiguous input the queue's pts advance by a
        // whole frame each packet, from -initial_padding.
        let removed = (self.frame_size as i64).min(self.remaining_samples.max(0));
        self.remaining_samples -= removed;
        let pts = self.packets * self.frame_size as i64 - self.lookahead as i64;
        self.packets += 1;
        let discard = self.frame_size as i64 - removed;
        let mut skip = 0;
        if self.output_delay > 0 {
            skip = self.output_delay.min(removed);
            self.output_delay = (self.output_delay - removed).max(0);
        }
        Ok(Packet { data: buf, pts, duration: removed as u32, skip_start: skip as u32, discard_padding: discard as u32 })
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        // SAFETY: created by copus_enc_open, closed once.
        unsafe { copus_enc_close(self.raw) };
    }
}

/// libopusdec.c's MAX_FRAME_SIZE: 120 ms at 48 kHz.
const MAX_FRAME_SIZE: usize = 960 * 6;

pub struct Decoder {
    raw: *mut RawDec,
    channels: usize,
    pre_skip: u32,
    /// Samples per channel still to drop from the front of the output.
    skip: usize,
}

// SAFETY: the libopus decoder is used from one thread at a time (&mut self).
unsafe impl Send for Decoder {}

impl Decoder {
    /// From an OpusHead (Ogg's first packet, WebM's CodecPrivate), read as libopus_decode_init
    /// reads FFmpeg's extradata. Nothing is skipped until [`Decoder::set_skip`] asks for it.
    pub fn new(head: &[u8]) -> Result<Decoder> {
        let mut channels = if head.len() >= 10 { head[9] as usize } else { 2 };
        if channels == 0 {
            channels = 2;
        }
        let (mut pre_skip, mut gain, mut family) = (0u32, 0i32, 0u8);
        if head.len() >= 19 {
            pre_skip = u16::from_le_bytes([head[10], head[11]]) as u32;
            gain = i16::from_le_bytes([head[16], head[17]]) as i32;
            family = head[18];
        }
        let (streams, coupled, mapping): (usize, usize, Vec<u8>);
        if head.len() >= 19 + 2 + channels {
            streams = head[19] as usize;
            coupled = head[20] as usize;
            if streams + coupled != channels {
                log::warn!("libopus: inconsistent channel mapping");
            }
            mapping = head[21..21 + channels].to_vec();
        } else {
            if channels > 2 || family != 0 {
                bail!("No channel mapping for {channels} channels.");
            }
            streams = 1;
            coupled = (channels > 1) as usize;
            mapping = [0u8, 1][..channels].to_vec();
        }
        let mapping = if (3..=8).contains(&channels) {
            // Vorbis order to FFmpeg order.
            (0..channels).map(|c| mapping[VORBIS_LAYOUT_OFFSETS[channels - 1][c] as usize]).collect()
        } else {
            mapping
        };
        let mut err = [0 as c_char; 256];
        // SAFETY: `mapping` has `channels` entries.
        let raw = unsafe { copus_dec_open(channels as c_int, streams as c_int, coupled as c_int, mapping.as_ptr(), gain, err.as_mut_ptr(), err.len() as c_int) };
        if raw.is_null() {
            // SAFETY: the shim wrote a NUL-terminated message.
            bail!("libopus: {}", unsafe { CStr::from_ptr(err.as_ptr()) }.to_string_lossy());
        }
        Ok(Decoder { raw, channels, pre_skip, skip: 0 })
    }

    pub fn channels(&self) -> u32 {
        self.channels as u32
    }

    /// Always 48000.
    pub fn sample_rate(&self) -> u32 {
        48000
    }

    /// The header's pre-skip (FFmpeg's decoder delay), in samples.
    pub fn pre_skip(&self) -> u32 {
        self.pre_skip
    }

    /// Drop the next `samples` samples (per channel) of output, e.g. `pre_skip()` at the start
    /// of a stream.
    pub fn set_skip(&mut self, samples: u32) {
        self.skip = samples as usize;
    }

    /// Reset the decoder state (a seek), as libopus_flush: the next packet may be the first of
    /// a stream, so the pre-skip is dropped again.
    pub fn reset(&mut self) {
        // SAFETY: valid handle.
        unsafe { copus_dec_reset(self.raw) };
        self.skip = self.pre_skip as usize;
    }

    /// Decode one packet into interleaved float samples at 48 kHz (FFmpeg's channel order).
    pub fn decode(&mut self, packet: &[u8]) -> Result<Vec<f32>> {
        let Ok(len) = i32::try_from(packet.len()) else {
            bail!("libopus: packet too large");
        };
        let mut pcm = vec![0f32; MAX_FRAME_SIZE * self.channels];
        // SAFETY: `pcm` holds MAX_FRAME_SIZE samples per channel; packet bytes are valid.
        let n = unsafe { copus_dec_decode(self.raw, packet.as_ptr(), len, pcm.as_mut_ptr(), MAX_FRAME_SIZE as c_int) };
        if n < 0 {
            bail!("Decoding error: {}", strerror(n));
        }
        let n = n as usize;
        pcm.truncate(n * self.channels);
        let drop = self.skip.min(n);
        self.skip -= drop;
        if drop > 0 {
            pcm.drain(..drop * self.channels);
        }
        Ok(pcm)
    }
}

impl Drop for Decoder {
    fn drop(&mut self) {
        // SAFETY: created by copus_dec_open, closed once.
        unsafe { copus_dec_close(self.raw) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::{Path, PathBuf};
    use std::process::Command;

    /// The reference ffmpeg: $CAPTARE_REF_FFMPEG, else `ffmpeg` on the PATH.
    fn ffmpeg() -> Option<PathBuf> {
        let p = std::env::var_os("CAPTARE_REF_FFMPEG").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("ffmpeg"));
        let ok = Command::new(&p).arg("-version").output().map(|o| o.status.success()).unwrap_or(false);
        if !ok {
            eprintln!("skipped: no reference ffmpeg (set CAPTARE_REF_FFMPEG or put ffmpeg on the PATH)");
        }
        ok.then_some(p)
    }

    fn run(ff: &Path, args: &[&str]) {
        let o = Command::new(ff).arg("-hide_banner").arg("-loglevel").arg("error").arg("-y").args(args).output().unwrap();
        assert!(o.status.success(), "ffmpeg {args:?}: {}", String::from_utf8_lossy(&o.stderr));
    }

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("captare-codecs-opus-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn f32s(b: &[u8]) -> Vec<f32> {
        b.as_chunks::<4>().0.iter().map(|c| f32::from_le_bytes(*c)).collect()
    }

    /// The packets of an Ogg stream (one logical stream).
    fn ogg_packets(d: &[u8]) -> Vec<Vec<u8>> {
        let mut out = Vec::new();
        let mut cur = Vec::new();
        let mut pos = 0;
        while pos + 27 <= d.len() {
            assert_eq!(&d[pos..pos + 4], b"OggS");
            let nseg = d[pos + 26] as usize;
            let lacing = &d[pos + 27..pos + 27 + nseg];
            let mut body = pos + 27 + nseg;
            for &l in lacing {
                cur.extend_from_slice(&d[body..body + l as usize]);
                body += l as usize;
                if l < 255 {
                    out.push(std::mem::take(&mut cur));
                }
            }
            pos = body;
        }
        out
    }

    fn snr_db(reference: &[f32], test: &[f32]) -> f64 {
        let n = reference.len().min(test.len());
        let (mut s, mut e) = (0f64, 0f64);
        for i in 0..n {
            s += (reference[i] as f64).powi(2);
            e += (reference[i] as f64 - test[i] as f64).powi(2);
        }
        10.0 * (s / e.max(1e-30)).log10()
    }

    fn case(ff: &Path, name: &str, channels: u32, source: &[&str]) {
        let dir = tmp(name);
        let raw = dir.join("in.raw");
        let mut args: Vec<&str> = source.to_vec();
        let ch = channels.to_string();
        args.extend(["-ac", &ch, "-ar", "48000", "-f", "f32le", raw.to_str().unwrap()]);
        run(ff, &args);
        let refp = dir.join("ref.opus");
        let mut enc_args = vec!["-f", "f32le", "-ar", "48000", "-ac", &ch];
        if channels == 6 {
            enc_args.extend(["-ch_layout", "5.1"]);
        } else if channels == 4 {
            enc_args.extend(["-ch_layout", "quad"]);
        }
        enc_args.extend(["-i", raw.to_str().unwrap(), "-c:a", "libopus", "-b:a", "128k", refp.to_str().unwrap()]);
        run(ff, &enc_args);
        let input = f32s(&std::fs::read(&raw).unwrap());
        let reference = std::fs::read(&refp).unwrap();
        let ref_packets = ogg_packets(&reference);

        let mut enc = Encoder::new(48000, channels, 128000).unwrap();
        let mut packets = Vec::new();
        // Uneven chunks, as a recorder would give them.
        for chunk in input.chunks(channels as usize * 1234) {
            packets.extend(enc.encode(chunk).unwrap());
        }
        packets.extend(enc.flush().unwrap());

        assert_eq!(enc.head(), ref_packets[0], "{name}: OpusHead");
        let ref_audio = &ref_packets[2..];
        let mine: usize = packets.iter().map(|p| p.data.len()).sum();
        let theirs: usize = ref_audio.iter().map(|p| p.len()).sum();
        let identical = packets.len() == ref_audio.len() && packets.iter().zip(ref_audio).all(|(a, b)| &a.data == b);
        let total: u64 = packets.iter().map(|p| p.duration as u64).sum();
        let n_in = (input.len() / channels as usize) as u64;
        assert_eq!(total, n_in + enc.initial_padding() as u64, "{name}: durations");
        assert_eq!(packets[0].pts, -(enc.initial_padding() as i64));
        assert_eq!(packets[0].skip_start, enc.initial_padding());

        // Decode my packets with my decoder, and the reference file with ffmpeg's libopus decoder.
        let mut dec = Decoder::new(&enc.head()).unwrap();
        dec.set_skip(dec.pre_skip());
        let mut decoded = Vec::new();
        for p in &packets {
            decoded.extend(dec.decode(&p.data).unwrap());
        }
        decoded.truncate(input.len());
        let refdec = dir.join("ref.raw");
        run(ff, &["-c:a", "libopus", "-request_sample_fmt", "flt", "-i", refp.to_str().unwrap(), "-f", "f32le", refdec.to_str().unwrap()]);
        let ffdec = f32s(&std::fs::read(&refdec).unwrap());
        let my_snr = snr_db(&input, &decoded);
        let ref_snr = snr_db(&input, &ffdec);
        let max_diff = decoded.iter().zip(&ffdec).map(|(a, b)| (a - b).abs()).fold(0f32, f32::max);
        eprintln!(
            "opus {name}: packets {} vs {} identical={identical}, bytes {mine} vs {theirs} ({:+.2}%), pre-skip {}, SNR {my_snr:.2} dB vs {ref_snr:.2} dB, decoded {} vs {} samples, max diff vs ffmpeg decode {max_diff:e}",
            packets.len(),
            ref_audio.len(),
            (mine as f64 / theirs as f64 - 1.0) * 100.0,
            enc.pre_skip(),
            decoded.len(),
            ffdec.len()
        );
        let c = channels as usize;
        let per = |d: &[f32]| -> Vec<String> {
            (0..c)
                .map(|k| {
                    let a: Vec<f32> = input.iter().skip(k).step_by(c).copied().collect();
                    let b: Vec<f32> = d.iter().skip(k).step_by(c).copied().collect();
                    format!("{:.1}", snr_db(&a, &b))
                })
                .collect()
        };
        let first_diff = packets.iter().zip(ref_audio).position(|(a, b)| &a.data != b);
        eprintln!("opus {name}: first differing packet {first_diff:?}, per-channel SNR mine {:?} ffmpeg {:?}", per(&decoded), per(&ffdec));
        assert_eq!(packets.len(), ref_audio.len(), "{name}: packet count");
        if identical {
            assert_eq!(decoded.len(), ffdec.len(), "{name}: decoded length");
            assert!(max_diff < 1e-6, "{name}: my decoder differs from ffmpeg's by {max_diff}");
        } else {
            assert!((my_snr - ref_snr).abs() <= 0.2, "{name}: SNR {my_snr} vs {ref_snr}");
            assert!((mine as f64 / theirs as f64 - 1.0).abs() <= 0.03, "{name}: size {mine} vs {theirs}");
            // Same packets through both decoders: decode the reference packets with mine.
            let mut dec = Decoder::new(&ref_packets[0]).unwrap();
            dec.set_skip(dec.pre_skip());
            let mut d2 = Vec::new();
            for p in ref_audio {
                d2.extend(dec.decode(p).unwrap());
            }
            d2.truncate(ffdec.len());
            let md = d2.iter().zip(&ffdec).map(|(a, b)| (a - b).abs()).fold(0f32, f32::max);
            assert!(md < 1e-6, "{name}: decoding the reference packets differs from ffmpeg by {md}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn opus_matches_ffmpeg_sine_stereo() {
        let Some(ff) = ffmpeg() else { return };
        case(&ff, "sine", 2, &["-f", "lavfi", "-i", "sine=frequency=440:d=3"]);
    }

    #[test]
    fn opus_matches_ffmpeg_noise_stereo() {
        let Some(ff) = ffmpeg() else { return };
        case(&ff, "noise", 2, &["-f", "lavfi", "-i", "anoisesrc=d=3:c=pink:r=48000:a=0.3"]);
    }

    #[test]
    fn opus_matches_ffmpeg_six_channels() {
        let Some(ff) = ffmpeg() else { return };
        let expr = "aevalsrc=0.3*sin(440*2*PI*t)|0.2*(random(0)*2-1)|0.3*sin(660*2*PI*t)|0.2*sin(80*2*PI*t)|0.2*(random(1)*2-1)|0.25*sin(1000*2*PI*t):c=5.1:s=48000:d=3";
        case(&ff, "six", 6, &["-f", "lavfi", "-i", expr]);
    }

    #[test]
    fn opus_matches_ffmpeg_mono_and_quad() {
        let Some(ff) = ffmpeg() else { return };
        case(&ff, "mono", 1, &["-f", "lavfi", "-i", "sine=frequency=440:d=3"]);
        let expr = "aevalsrc=0.3*sin(440*2*PI*t)|0.3*sin(550*2*PI*t)|0.3*sin(660*2*PI*t)|0.2*sin(80*2*PI*t):c=quad:s=48000:d=3";
        case(&ff, "quad", 4, &["-f", "lavfi", "-i", expr]);
    }

    #[test]
    fn opus_short_input_and_mono() {
        // Less than a frame, mono: one short frame plus the lookahead drain.
        let mut enc = Encoder::new(48000, 1, 64000).unwrap();
        assert!(enc.encode(&vec![0.1f32; 500]).unwrap().is_empty());
        let p = enc.flush().unwrap();
        let total: u32 = p.iter().map(|p| p.duration).sum();
        assert_eq!(total, 500 + enc.initial_padding());
        assert_eq!(enc.head().len(), 19);
        // Nothing in, nothing out.
        let mut enc = Encoder::new(48000, 2, 128000).unwrap();
        assert!(enc.flush().unwrap().is_empty());
    }
}
