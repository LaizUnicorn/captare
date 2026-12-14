//! MP3 with LAME, set up as FFmpeg's `-c:a libmp3lame -q:a <q>` sets it up
//! (libavcodec/libmp3lame.c with its default options): joint stereo for 2 channels (mono for
//! 1), input and output rate the same, VBR (vbr_default, LAME's mtrh) at quality q (through
//! FFmpeg's lambda round trip), lame_set_quality left at LAME's default (no
//! compression_level), no Xing/LAME tag from LAME (the mp3 muxer writes it), bit reservoir on,
//! copyright off, original on. Float input is scaled by 32768 and fed with
//! lame_encode_buffer_float one frame (lame_get_framesize samples) at a time, the last frame
//! short, then lame_encode_flush.
//!
//! [`Encoder::initial_padding`], [`Encoder::encoder_delay`] and [`Encoder::padding`] are what
//! FFmpeg reports: the encoder's initial_padding, and the delay/padding its mp3 muxer writes
//! into the LAME tag from the packets' skip-samples side data.

use std::ffi::c_int;

use anyhow::{Result, bail};

#[repr(C)]
struct Raw {
    _private: [u8; 0],
}

unsafe extern "C" {
    fn lame_init() -> *mut Raw;
    fn lame_set_num_channels(g: *mut Raw, n: c_int) -> c_int;
    fn lame_set_mode(g: *mut Raw, mode: c_int) -> c_int;
    fn lame_set_in_samplerate(g: *mut Raw, rate: c_int) -> c_int;
    fn lame_set_out_samplerate(g: *mut Raw, rate: c_int) -> c_int;
    fn lame_set_VBR(g: *mut Raw, mode: c_int) -> c_int;
    fn lame_set_VBR_quality(g: *mut Raw, q: f32) -> c_int;
    fn lame_set_bWriteVbrTag(g: *mut Raw, on: c_int) -> c_int;
    fn lame_set_disable_reservoir(g: *mut Raw, off: c_int) -> c_int;
    fn lame_set_copyright(g: *mut Raw, on: c_int) -> c_int;
    fn lame_set_original(g: *mut Raw, on: c_int) -> c_int;
    fn lame_init_params(g: *mut Raw) -> c_int;
    fn lame_get_encoder_delay(g: *const Raw) -> c_int;
    fn lame_get_framesize(g: *const Raw) -> c_int;
    fn lame_encode_buffer_float(g: *mut Raw, l: *const f32, r: *const f32, nsamples: c_int, out: *mut u8, out_size: c_int) -> c_int;
    fn lame_encode_flush(g: *mut Raw, out: *mut u8, out_size: c_int) -> c_int;
    fn lame_close(g: *mut Raw) -> c_int;
}

// lame.h
const JOINT_STEREO: c_int = 1;
const MONO: c_int = 3;
const VBR_DEFAULT: c_int = 4; // vbr_mtrh

/// FFmpeg's FF_QP2LAMBDA (-q:a goes into global_quality as q * 118, truncated).
const FF_QP2LAMBDA: f64 = 118.0;

/// libmp3lame.c's sample rates.
const RATES: [u32; 9] = [44100, 48000, 32000, 22050, 24000, 16000, 11025, 12000, 8000];

pub struct Encoder {
    raw: *mut Raw,
    channels: usize,
    frame_size: usize,
    initial_padding: u32,
    /// Interleaved input not yet a whole frame.
    pending: Vec<f32>,
    /// Encoded bytes not yet split into frames.
    out: Vec<u8>,
    /// MP3 frames handed out so far (FFmpeg's packets).
    frames: u64,
    /// Samples per channel given so far.
    samples: u64,
    got_input: bool,
    flushed: bool,
}

// SAFETY: the LAME handle is used from one thread at a time (&mut self).
unsafe impl Send for Encoder {}

impl Encoder {
    /// `channels` 1 or 2 (interleaved), `vbr_quality` the `-q:a` value (0 best - 9).
    pub fn new(sample_rate: u32, channels: u32, vbr_quality: f32) -> Result<Encoder> {
        if !RATES.contains(&sample_rate) {
            bail!("libmp3lame: unsupported sample rate {sample_rate}");
        }
        if channels != 1 && channels != 2 {
            bail!("libmp3lame: {channels} channels (1 or 2 only)");
        }
        // SAFETY: plain allocation; checked below.
        let raw = unsafe { lame_init() };
        if raw.is_null() {
            bail!("lame_init failed");
        }
        let mut e = Encoder {
            raw,
            channels: channels as usize,
            frame_size: 0,
            initial_padding: 0,
            pending: Vec::new(),
            out: Vec::new(),
            frames: 0,
            samples: 0,
            got_input: false,
            flushed: false,
        };
        let q = (FF_QP2LAMBDA * vbr_quality as f64) as i32 as f32 / FF_QP2LAMBDA as f32;
        // SAFETY: valid handle; mp3lame_encode_init's calls in its order.
        unsafe {
            lame_set_num_channels(raw, channels as c_int);
            lame_set_mode(raw, if channels > 1 { JOINT_STEREO } else { MONO });
            lame_set_in_samplerate(raw, sample_rate as c_int);
            lame_set_out_samplerate(raw, sample_rate as c_int);
            lame_set_VBR(raw, VBR_DEFAULT);
            lame_set_VBR_quality(raw, q);
            lame_set_bWriteVbrTag(raw, 0);
            lame_set_disable_reservoir(raw, 0);
            lame_set_copyright(raw, 0);
            lame_set_original(raw, 1);
            if lame_init_params(raw) < 0 {
                bail!("lame_init_params failed for {sample_rate} Hz, {channels} channels, quality {vbr_quality}");
            }
            e.initial_padding = (lame_get_encoder_delay(raw) + 528 + 1) as u32;
            e.frame_size = lame_get_framesize(raw).max(1) as usize;
        }
        Ok(e)
    }

    /// Samples per channel in an MP3 frame (1152, or 576 below 32 kHz).
    pub fn frame_size(&self) -> usize {
        self.frame_size
    }

    /// FFmpeg's initial_padding: LAME's encoder delay + 528 + 1 (the decoder delay).
    pub fn initial_padding(&self) -> u32 {
        self.initial_padding
    }

    /// The encoder delay FFmpeg's mp3 muxer writes into the LAME tag: the first packet's
    /// skip samples (min(initial_padding, its samples)) - 529.
    pub fn encoder_delay(&self) -> u32 {
        let first = (self.frame_size as u64).min(self.samples + self.initial_padding as u64);
        (self.initial_padding as u64).min(first).saturating_sub(529) as u32
    }

    /// The padding FFmpeg's mp3 muxer writes into the LAME tag, once flushed: the samples the
    /// last packets carry beyond the input (their discard padding) + 529, or 0 when none.
    pub fn padding(&self) -> u32 {
        let carried = self.frames * self.frame_size as u64;
        let real = self.samples + self.initial_padding as u64;
        if carried > real { (carried - real + 529) as u32 } else { 0 }
    }

    /// MP3 frames produced so far.
    pub fn frames(&self) -> u64 {
        self.frames
    }

    /// Encode interleaved float samples (-1..1); returns the whole MP3 frames ready so far.
    pub fn encode(&mut self, samples: &[f32]) -> Result<Vec<u8>> {
        if self.flushed {
            bail!("libmp3lame: encode after flush");
        }
        if !samples.len().is_multiple_of(self.channels) {
            bail!("libmp3lame: {} samples is not a whole number of {}-channel frames", samples.len(), self.channels);
        }
        self.pending.extend_from_slice(samples);
        let whole = self.frame_size * self.channels;
        let mut done = 0;
        while self.pending.len() - done >= whole {
            let frame = self.pending[done..done + whole].to_vec();
            self.encode_frame(&frame)?;
            done += whole;
        }
        self.pending.drain(..done);
        Ok(self.take_frames())
    }

    /// The last short frame, LAME's flush, and every frame left.
    pub fn flush(&mut self) -> Result<Vec<u8>> {
        if self.flushed {
            return Ok(Vec::new());
        }
        self.flushed = true;
        if !self.pending.is_empty() {
            let frame = std::mem::take(&mut self.pending);
            self.encode_frame(&frame)?;
        }
        if self.got_input {
            let mut buf = vec![0u8; 7200 + 2 * 1152 + 1152 / 4 + 1000];
            // SAFETY: valid handle; `buf` has the length given.
            let n = unsafe { lame_encode_flush(self.raw, buf.as_mut_ptr(), buf.len() as c_int) };
            if n < 0 {
                bail!("lame_encode_flush failed ({n})");
            }
            self.out.extend_from_slice(&buf[..n as usize]);
        }
        let out = self.take_frames();
        if !self.out.is_empty() {
            bail!("libmp3lame: {} bytes left that are not a whole MP3 frame", self.out.len());
        }
        Ok(out)
    }

    /// One frame of up to frame_size samples per channel, interleaved.
    fn encode_frame(&mut self, frame: &[f32]) -> Result<()> {
        let n = frame.len() / self.channels;
        // vector_fmul_scalar(..., 32768.0f) into planar buffers.
        let mut l = vec![0f32; n];
        let mut r = vec![0f32; if self.channels == 2 { n } else { 0 }];
        for i in 0..n {
            l[i] = frame[i * self.channels] * 32768.0;
            if self.channels == 2 {
                r[i] = frame[i * 2 + 1] * 32768.0;
            }
        }
        // LAME's worst case: 1.25 * samples + 7200.
        let mut buf = vec![0u8; n * 5 / 4 + 7200 + 2 * 1152];
        let rp = if self.channels == 2 { r.as_ptr() } else { std::ptr::null() };
        // SAFETY: valid handle; the planes hold n samples; `buf` has the length given.
        let res = unsafe { lame_encode_buffer_float(self.raw, l.as_ptr(), rp, n as c_int, buf.as_mut_ptr(), buf.len() as c_int) };
        if res < 0 {
            bail!("lame_encode_buffer_float failed ({res})");
        }
        self.out.extend_from_slice(&buf[..res as usize]);
        self.samples += n as u64;
        self.got_input = true;
        Ok(())
    }

    /// Whole frames off the front of the output (the frame sizes from their headers, as
    /// FFmpeg splits LAME's output into packets).
    fn take_frames(&mut self) -> Vec<u8> {
        let mut pos = 0;
        while let Some(len) = frame_len(&self.out[pos..]) {
            if pos + len > self.out.len() {
                break;
            }
            pos += len;
            self.frames += 1;
        }
        self.out.drain(..pos).collect()
    }
}

/// The length of the MP3 frame at the start of `d` (from its header), if a whole header is there.
fn frame_len(d: &[u8]) -> Option<usize> {
    if d.len() < 4 || d[0] != 0xff || d[1] & 0xe0 != 0xe0 {
        return None;
    }
    let version = (d[1] >> 3) & 3; // 3 = MPEG-1, 2 = MPEG-2, 0 = MPEG-2.5
    let layer = (d[1] >> 1) & 3; // 1 = layer III
    let bitrate_index = (d[2] >> 4) as usize;
    let rate_index = ((d[2] >> 2) & 3) as usize;
    let padding = ((d[2] >> 1) & 1) as usize;
    if layer != 1 || version == 1 || bitrate_index == 0 || bitrate_index == 15 || rate_index == 3 {
        return None;
    }
    const BR1: [usize; 15] = [0, 32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320];
    const BR2: [usize; 15] = [0, 8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160];
    const SR: [usize; 3] = [44100, 48000, 32000];
    let (kbps, rate, coef) = match version {
        3 => (BR1[bitrate_index], SR[rate_index], 144),
        2 => (BR2[bitrate_index], SR[rate_index] / 2, 72),
        _ => (BR2[bitrate_index], SR[rate_index] / 4, 72),
    };
    Some(coef * kbps * 1000 / rate + padding)
}

impl Drop for Encoder {
    fn drop(&mut self) {
        // SAFETY: created by lame_init, closed once.
        unsafe { lame_close(self.raw) };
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

    fn f32s(b: &[u8]) -> Vec<f32> {
        b.as_chunks::<4>().0.iter().map(|c| f32::from_le_bytes(*c)).collect()
    }

    /// The audio frames of ffmpeg's .mp3 (ID3v2 and its Xing/Info frame skipped) and the
    /// LAME tag's delay and padding.
    fn split_ref(d: &[u8]) -> (Vec<u8>, u32, u32) {
        let mut pos = 0;
        if &d[..3] == b"ID3" {
            let size = ((d[6] as usize) << 21) | ((d[7] as usize) << 14) | ((d[8] as usize) << 7) | d[9] as usize;
            pos = 10 + size;
        }
        let len = frame_len(&d[pos..]).unwrap();
        let xing = &d[pos..pos + len];
        let off = xing.windows(4).position(|w| w == b"Xing" || w == b"Info").expect("Xing frame");
        let v = ((xing[off + 141] as u32) << 16) | ((xing[off + 142] as u32) << 8) | xing[off + 143] as u32;
        (d[pos + len..].to_vec(), v >> 12, v & 0xfff)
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

    fn count_frames(mut d: &[u8]) -> usize {
        let mut n = 0;
        while let Some(l) = frame_len(d) {
            d = &d[l.min(d.len())..];
            n += 1;
        }
        n
    }

    fn case(ff: &Path, name: &str, rate: u32, channels: u32, source: &[&str]) {
        let dir = std::env::temp_dir().join(format!("captare-codecs-lame-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let raw = dir.join("in.raw");
        let (rs, cs) = (rate.to_string(), channels.to_string());
        let mut args: Vec<&str> = source.to_vec();
        args.extend(["-ac", &cs, "-ar", &rs, "-f", "f32le", raw.to_str().unwrap()]);
        run(ff, &args);
        let refp = dir.join("ref.mp3");
        run(ff, &["-f", "f32le", "-ar", &rs, "-ac", &cs, "-i", raw.to_str().unwrap(), "-c:a", "libmp3lame", "-q:a", "2", "-f", "mp3", refp.to_str().unwrap()]);
        let input = f32s(&std::fs::read(&raw).unwrap());
        let (ref_frames, ref_delay, ref_padding) = split_ref(&std::fs::read(&refp).unwrap());

        let mut enc = Encoder::new(rate, channels, 2.0).unwrap();
        let mut mine = Vec::new();
        for chunk in input.chunks(channels as usize * 777) {
            mine.extend(enc.encode(chunk).unwrap());
        }
        mine.extend(enc.flush().unwrap());
        let identical = mine == ref_frames;
        let (nm, nr) = (count_frames(&mine), count_frames(&ref_frames));
        // Decode both (ffmpeg's mp3 decoder; mine as a bare stream without delay info).
        let minep = dir.join("mine.mp3");
        std::fs::write(&minep, &mine).unwrap();
        let rawref = dir.join("ref_frames.mp3");
        std::fs::write(&rawref, &ref_frames).unwrap();
        let (md, rd) = (dir.join("mine.raw"), dir.join("ref.raw"));
        run(ff, &["-i", minep.to_str().unwrap(), "-f", "f32le", md.to_str().unwrap()]);
        run(ff, &["-i", rawref.to_str().unwrap(), "-f", "f32le", rd.to_str().unwrap()]);
        let (mdec, rdec) = (f32s(&std::fs::read(&md).unwrap()), f32s(&std::fs::read(&rd).unwrap()));
        let between = snr_db(&rdec, &mdec);
        eprintln!(
            "mp3 {name}: {} vs {} bytes identical={identical}, frames {nm} vs {nr} (counted {}), delay {} vs {ref_delay}, padding {} vs {ref_padding}, initial_padding {}, decoded SNR mine-vs-ref {between:.2} dB",
            mine.len(),
            ref_frames.len(),
            enc.frames(),
            enc.encoder_delay(),
            enc.padding(),
            enc.initial_padding()
        );
        assert_eq!(nm, nr, "{name}: frame count");
        assert_eq!(enc.frames() as usize, nm);
        assert_eq!((enc.encoder_delay(), enc.padding()), (ref_delay, ref_padding), "{name}: delay/padding");
        if !identical {
            assert!((mine.len() as f64 / ref_frames.len() as f64 - 1.0).abs() <= 0.03, "{name}: size");
            assert!(between > 30.0, "{name}: decoded SNR {between}");
        }
        if std::env::var_os("CAPTARE_TEST_KEEP").is_none() {
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    #[test]
    fn lame_matches_ffmpeg_sine_stereo() {
        let Some(ff) = ffmpeg() else { return };
        case(&ff, "sine", 44100, 2, &["-f", "lavfi", "-i", "sine=frequency=440:d=3:sample_rate=44100"]);
    }

    #[test]
    fn lame_matches_ffmpeg_noise_stereo_48k() {
        let Some(ff) = ffmpeg() else { return };
        case(&ff, "noise", 48000, 2, &["-f", "lavfi", "-i", "anoisesrc=d=3:c=pink:r=48000:a=0.3"]);
    }

    #[test]
    fn lame_matches_ffmpeg_mono() {
        let Some(ff) = ffmpeg() else { return };
        case(&ff, "mono", 44100, 1, &["-f", "lavfi", "-i", "sine=frequency=1000:d=2.3:sample_rate=44100"]);
    }
}
