//! WAV writer for 16-bit PCM (what `ffmpeg -c:a pcm_s16le -f wav` wrote).
//!
//! Follows FFmpeg's libavformat/wavenc.c (header, data-size fix-up, the `rf64` option) and
//! libavformat/riffenc.c (`ff_put_wav_header`, `ff_riff_write_info`), plus the float to s16
//! conversion of libswresample/audioconvert.c. Rust port of FFmpeg (LGPL-2.1-or-later), see
//! NOTICE.
//!
//! The output is byte-for-byte FFmpeg's for the same samples. The one deliberate difference:
//! where the ffmpeg command line put `ISFT=Lavf...` in a LIST/INFO chunk, this writes
//! [`WavOptions::software`] (`"Captare"` by default), or no LIST chunk at all when that is `None`
//! (what ffmpeg does with `-fflags +bitexact`).

use std::io::{Seek, SeekFrom, Write};

use anyhow::{Result, bail};

/// When to switch to RF64 (FFmpeg's `-rf64` option).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Rf64 {
    /// Plain RIFF; past 4 GiB the sizes stay at 0xFFFFFFFF (FFmpeg's default, `-rf64 never`).
    #[default]
    Never,
    /// Reserve room (a 36-byte JUNK chunk) and turn the file into RF64 at the end if it grew
    /// past 4 GiB (`-rf64 auto`).
    Auto,
    /// Always RF64 (`-rf64 always`).
    Always,
}

/// Options of [`WavWriter::with_options`].
#[derive(Debug, Clone, PartialEq)]
pub struct WavOptions {
    /// Written as the LIST/INFO `ISFT` (software) entry; `None` writes no LIST chunk.
    pub software: Option<String>,
    /// The channel layout as a WAVEFORMATEXTENSIBLE `dwChannelMask` (FFmpeg's native layout
    /// mask); 0 means "unspecified order". Mono (0x4) and stereo (0x3) get the plain 16-byte
    /// header, as do unspecified layouts at 48 kHz and below; anything else the extensible one.
    pub channel_mask: u64,
    pub rf64: Rf64,
}

impl WavOptions {
    /// The defaults for `channels`: software "Captare", FFmpeg's default layout for the
    /// channel count ([`default_channel_mask`]), no RF64.
    pub fn new(channels: u16) -> WavOptions {
        WavOptions { software: Some("Captare".into()), channel_mask: default_channel_mask(channels), rf64: Rf64::Never }
    }
}

/// FFmpeg's default channel layout for a channel count (`av_channel_layout_default`), as a
/// mask; 0 (unspecified) for counts it has no layout for.
pub fn default_channel_mask(channels: u16) -> u64 {
    match channels {
        1 => 0x4,   // mono
        2 => 0x3,   // stereo
        3 => 0xB,   // 2.1
        4 => 0x107, // 4.0
        5 => 0x37,  // 5.0(back)
        6 => 0x3F,  // 5.1(back)
        7 => 0x70F, // 6.1
        8 => 0x63F, // 7.1
        _ => 0,
    }
}

/// Float to s16 as libswresample converts it: `av_clip_int16(lrintf(x * 32768))`, rounding
/// half to even. NaN gives 0 and values beyond the range saturate (FFmpeg's result there
/// depends on the platform).
#[inline]
pub fn f32_to_s16(x: f32) -> i16 {
    if x.is_nan() {
        return 0;
    }
    (x * 32768.0).round_ties_even().clamp(-32768.0, 32767.0) as i16
}

/// Writes a 16-bit PCM WAV file. Call [`WavWriter::finish`] at the end: it fills in the sizes.
pub struct WavWriter<W: Write + Seek> {
    w: W,
    /// Where the file starts in `w` (FFmpeg's offsets are from 0).
    base: u64,
    /// Bytes written so far (the current position, relative to `base`).
    pos: u64,
    channels: u16,
    sample_rate: u32,
    opts: WavOptions,
    /// Offset of the `fmt ` chunk's data (FFmpeg's `ds64` in RF64 auto mode).
    fmt_data: u64,
    /// Offset of the `data` chunk's data.
    data: u64,
    /// Samples (all channels) written, to catch a partial last frame.
    samples: u64,
    buf: Vec<u8>,
    finished: bool,
}

impl<W: Write + Seek> WavWriter<W> {
    /// A writer with [`WavOptions::new`]; writes the header right away.
    pub fn new(w: W, sample_rate: u32, channels: u16) -> Result<WavWriter<W>> {
        WavWriter::with_options(w, sample_rate, channels, WavOptions::new(channels))
    }

    pub fn with_options(mut w: W, sample_rate: u32, channels: u16, opts: WavOptions) -> Result<WavWriter<W>> {
        if channels == 0 || sample_rate == 0 {
            bail!("WAV: {channels} channels at {sample_rate} Hz");
        }
        let base = w.stream_position()?;
        let mut me = WavWriter {
            w,
            base,
            pos: 0,
            channels,
            sample_rate,
            opts,
            fmt_data: 0,
            data: 0,
            samples: 0,
            buf: Vec::new(),
            finished: false,
        };
        me.write_header()?;
        Ok(me)
    }

    fn put(&mut self, b: &[u8]) -> Result<()> {
        self.w.write_all(b)?;
        self.pos += b.len() as u64;
        Ok(())
    }

    fn seek(&mut self, pos: u64) -> Result<()> {
        self.w.seek(SeekFrom::Start(self.base + pos))?;
        self.pos = pos;
        Ok(())
    }

    /// `ff_start_tag`: the fourcc and a placeholder size; returns where the data starts.
    fn start_tag(&mut self, tag: &[u8; 4]) -> Result<u64> {
        self.put(tag)?;
        self.put(&u32::MAX.to_le_bytes())?;
        Ok(self.pos)
    }

    /// `ff_end_tag`: pad to even, write the size at `start - 4`, come back.
    fn end_tag(&mut self, start: u64) -> Result<()> {
        let mut pos = self.pos;
        if pos & 1 == 1 {
            self.put(&[0])?;
        }
        self.seek(start - 4)?;
        self.put(&((pos - start) as u32).to_le_bytes())?;
        pos = (pos + 1) & !1;
        self.seek(pos)
    }

    fn extensible(&self) -> bool {
        let m = self.opts.channel_mask;
        (m != 0 && m != 0x4 && m != 0x3) || self.sample_rate > 48000
    }

    /// `ff_put_wav_header` for pcm_s16le.
    fn wav_header(&self) -> Vec<u8> {
        let mut h = Vec::with_capacity(40);
        let ext = self.extensible();
        let bps = 16u16;
        let blkalign = bps as u32 * self.channels as u32 / 8;
        h.extend_from_slice(&(if ext { 0xFFFEu16 } else { 1 }).to_le_bytes());
        h.extend_from_slice(&self.channels.to_le_bytes());
        h.extend_from_slice(&self.sample_rate.to_le_bytes());
        h.extend_from_slice(&(self.sample_rate.wrapping_mul(blkalign)).to_le_bytes());
        h.extend_from_slice(&(blkalign as u16).to_le_bytes());
        h.extend_from_slice(&bps.to_le_bytes());
        if ext {
            // Masks beyond the WAVEFORMATEXTENSIBLE bits are written as 0 (normal compliance).
            let mask = if self.opts.channel_mask < 0x40000 { self.opts.channel_mask as u32 } else { 0 };
            h.extend_from_slice(&22u16.to_le_bytes());
            h.extend_from_slice(&bps.to_le_bytes());
            h.extend_from_slice(&mask.to_le_bytes());
            // KSDATAFORMAT_SUBTYPE_PCM
            for v in [1u32, 0x0010_0000, 0xAA00_0080, 0x719B_3800] {
                h.extend_from_slice(&v.to_le_bytes());
            }
        }
        h
    }

    fn write_header(&mut self) -> Result<()> {
        let always = self.opts.rf64 == Rf64::Always;
        self.put(if always { b"RF64" } else { b"RIFF" })?;
        self.put(&u32::MAX.to_le_bytes())?;
        self.put(b"WAVE")?;
        if always {
            self.put(b"ds64")?;
            self.put(&28u32.to_le_bytes())?;
            self.fmt_data = self.pos; // the ds64 data
            self.put(&[0; 28])?;
        }
        let fmt = self.start_tag(b"fmt ")?;
        let hdr = self.wav_header();
        self.put(&hdr)?;
        self.end_tag(fmt)?;
        if self.opts.rf64 == Rf64::Auto {
            self.put(b"JUNK")?;
            self.put(&28u32.to_le_bytes())?;
            self.put(&[0; 28])?;
            self.fmt_data = fmt;
        }
        // ff_riff_write_info: only when there is something to write.
        if let Some(sw) = self.opts.software.clone().filter(|s| !s.is_empty()) {
            let list = self.start_tag(b"LIST")?;
            self.put(b"INFO")?;
            let len = sw.len() as u32 + 1;
            self.put(b"ISFT")?;
            self.put(&len.to_le_bytes())?;
            self.put(sw.as_bytes())?;
            self.put(&[0])?;
            if len & 1 == 1 {
                self.put(&[0])?;
            }
            self.end_tag(list)?;
        }
        self.data = self.start_tag(b"data")?;
        Ok(())
    }

    /// Appends interleaved samples.
    pub fn write_samples(&mut self, samples: &[i16]) -> Result<()> {
        let mut buf = std::mem::take(&mut self.buf);
        for chunk in samples.chunks(16384) {
            buf.clear();
            for s in chunk {
                buf.extend_from_slice(&s.to_le_bytes());
            }
            self.put(&buf)?;
        }
        self.buf = buf;
        self.samples += samples.len() as u64;
        Ok(())
    }

    /// Appends interleaved float samples, converted as FFmpeg does ([`f32_to_s16`]).
    pub fn write_samples_f32(&mut self, samples: &[f32]) -> Result<()> {
        let mut buf = std::mem::take(&mut self.buf);
        for chunk in samples.chunks(16384) {
            buf.clear();
            for &s in chunk {
                buf.extend_from_slice(&f32_to_s16(s).to_le_bytes());
            }
            self.put(&buf)?;
        }
        self.buf = buf;
        self.samples += samples.len() as u64;
        Ok(())
    }

    /// Sample frames (per channel) written so far.
    pub fn frames_written(&self) -> u64 {
        self.samples / self.channels as u64
    }

    /// `wav_write_trailer`: fills in the chunk sizes (RF64 if asked and needed) and returns the
    /// writer, positioned at the end of the file.
    pub fn finish(mut self) -> Result<W> {
        self.finalize()?;
        self.w.flush()?;
        // Moving `w` out of a value whose other fields drop normally.
        let WavWriter { w, .. } = self;
        Ok(w)
    }

    fn finalize(&mut self) -> Result<()> {
        if self.finished {
            return Ok(());
        }
        self.finished = true;
        if !self.samples.is_multiple_of(self.channels as u64) {
            log::warn!("WAV: {} samples is not a whole number of {}-channel frames", self.samples, self.channels);
        }
        let data_size = self.pos - self.data;
        if data_size < u32::MAX as u64 {
            let d = self.data;
            self.end_tag(d)?;
        }
        let file_size = self.pos;
        let mut rf64 = false;
        if self.opts.rf64 == Rf64::Always || (self.opts.rf64 == Rf64::Auto && file_size - 8 > u32::MAX as u64) {
            rf64 = true;
        } else if file_size - 8 <= u32::MAX as u64 {
            self.seek(4)?;
            self.put(&((file_size - 8) as u32).to_le_bytes())?;
            self.seek(file_size)?;
        } else {
            log::error!("WAV: file size {file_size} is too big for RIFF, the header will be broken (use RF64)");
        }
        if rf64 {
            let number_of_samples = self.frames_written();
            self.seek(0)?;
            self.put(b"RF64")?;
            self.put(&u32::MAX.to_le_bytes())?;
            // ds64 (in auto mode over the fmt and JUNK chunks), then fmt after it.
            let ds64 = self.fmt_data;
            self.seek(ds64 - 8)?;
            self.put(b"ds64")?;
            self.put(&28u32.to_le_bytes())?;
            self.put(&(file_size - 8).to_le_bytes())?;
            self.put(&data_size.to_le_bytes())?;
            self.put(&number_of_samples.to_le_bytes())?;
            self.put(&0u32.to_le_bytes())?;
            let fmt = self.start_tag(b"fmt ")?;
            let hdr = self.wav_header();
            self.put(&hdr)?;
            self.end_tag(fmt)?;
            let d = self.data;
            self.seek(d - 4)?;
            self.put(&u32::MAX.to_le_bytes())?;
            self.seek(file_size)?;
        }
        Ok(())
    }
}

/// Finding and running the reference ffmpeg in the tests of the audio file writers.
#[cfg(test)]
pub(crate) mod test_ffmpeg {
    use std::path::{Path, PathBuf};
    use std::process::Command;

    /// `CAPTARE_REF_FFMPEG`, else `ffmpeg` on PATH; `None` (with a note) when neither runs.
    pub fn ffmpeg() -> Option<PathBuf> {
        let p = std::env::var_os("CAPTARE_REF_FFMPEG").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("ffmpeg"));
        match Command::new(&p).arg("-version").output() {
            Ok(o) if o.status.success() => Some(p),
            _ => {
                eprintln!("skipped: no reference ffmpeg (set CAPTARE_REF_FFMPEG or put ffmpeg on PATH)");
                None
            }
        }
    }

    /// Runs ffmpeg with `-hide_banner -v error -y` and the arguments; panics on failure.
    /// Returns what it printed on stderr.
    pub fn run<S: AsRef<std::ffi::OsStr>>(ff: &Path, args: &[S]) -> String {
        let o = Command::new(ff).args(["-hide_banner", "-nostdin", "-v", "error", "-y"]).args(args).output().unwrap();
        let err = String::from_utf8_lossy(&o.stderr).into_owned();
        assert!(o.status.success(), "ffmpeg failed: {err}");
        err
    }

    /// Decodes `path` to raw samples of format `fmt` (s16le, f32le); asserts ffmpeg printed
    /// no errors.
    pub fn decode(ff: &Path, path: &Path, fmt: &str) -> Vec<u8> {
        let o = Command::new(ff)
            .args(["-hide_banner", "-nostdin", "-v", "error", "-i"])
            .arg(path)
            .args(["-f", fmt, "-"])
            .output()
            .unwrap();
        let err = String::from_utf8_lossy(&o.stderr);
        assert!(o.status.success() && err.trim().is_empty(), "ffmpeg decoding {}: {err}", path.display());
        o.stdout
    }

    /// The "Duration: ..." ffmpeg reports for a file.
    #[allow(dead_code)]
    pub fn duration(ff: &Path, path: &Path) -> String {
        let o = Command::new(ff).args(["-hide_banner", "-nostdin", "-i"]).arg(path).output().unwrap();
        let err = String::from_utf8_lossy(&o.stderr);
        let line = err.lines().find(|l| l.contains("Duration:")).unwrap_or_default();
        line.trim().split(',').next().unwrap_or_default().to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::test_ffmpeg as tf;
    use std::io::Cursor;

    fn noise(n: usize, seed: u32) -> Vec<i16> {
        let mut x = seed;
        (0..n)
            .map(|i| {
                x = x.wrapping_mul(1664525).wrapping_add(1013904223);
                if i % 97 == 0 { i16::MIN } else { (x >> 16) as i16 }
            })
            .collect()
    }

    fn ours(rate: u32, ch: u16, samples: &[i16], opts: WavOptions) -> Vec<u8> {
        let mut w = WavWriter::with_options(Cursor::new(Vec::new()), rate, ch, opts).unwrap();
        // In uneven pieces, as an encoder loop would.
        let mut rest = samples;
        let mut k = 1;
        while !rest.is_empty() {
            let n = (k * 333 * ch as usize).min(rest.len());
            w.write_samples(&rest[..n]).unwrap();
            rest = &rest[n..];
            k += 1;
        }
        w.finish().unwrap().into_inner()
    }

    #[test]
    fn wav_header_layout() {
        let b = ours(44100, 2, &[1, -1, 2, -2], WavOptions::new(2));
        assert_eq!(&b[0..4], b"RIFF");
        assert_eq!(u32::from_le_bytes(b[4..8].try_into().unwrap()) as usize, b.len() - 8);
        assert_eq!(&b[36..40], b"LIST");
        assert_eq!(&b[48..52], b"ISFT");
        assert_eq!(&b[56..64], b"Captare\0");
        assert_eq!(&b[64..68], b"data");
        assert_eq!(u32::from_le_bytes(b[68..72].try_into().unwrap()), 8);
    }

    #[test]
    fn wav_f32_conversion() {
        assert_eq!(f32_to_s16(0.0), 0);
        assert_eq!(f32_to_s16(1.0), 32767);
        assert_eq!(f32_to_s16(-1.0), -32768);
        assert_eq!(f32_to_s16(-2.0), -32768);
        // lrintf: half to even.
        assert_eq!(f32_to_s16(0.5 / 32768.0), 0);
        assert_eq!(f32_to_s16(1.5 / 32768.0), 2);
        assert_eq!(f32_to_s16(-1.5 / 32768.0), -2);
        assert_eq!(f32_to_s16(f32::NAN), 0);
    }

    #[test]
    fn wav_rf64_auto_and_always() {
        let s = noise(1000, 3);
        // Auto, small file: RIFF with a JUNK chunk after fmt (what ffmpeg -rf64 auto writes).
        let mut o = WavOptions::new(2);
        o.rf64 = Rf64::Auto;
        let b = ours(44100, 2, &s, o);
        assert_eq!(&b[0..4], b"RIFF");
        assert_eq!(&b[36..40], b"JUNK");
        let mut o = WavOptions::new(2);
        o.rf64 = Rf64::Always;
        let b = ours(44100, 2, &s, o);
        assert_eq!(&b[0..4], b"RF64");
        assert_eq!(&b[12..16], b"ds64");
        assert_eq!(u64::from_le_bytes(b[20..28].try_into().unwrap()) as usize, b.len() - 8);
        assert_eq!(u64::from_le_bytes(b[28..36].try_into().unwrap()), 2000);
        assert_eq!(u64::from_le_bytes(b[36..44].try_into().unwrap()), 500);
    }

    /// Byte-for-byte against ffmpeg, for the layouts Captare can hand it.
    #[test]
    fn wav_matches_ffmpeg() {
        let Some(ff) = tf::ffmpeg() else { return };
        let dir = tempfile::tempdir().unwrap();
        let cases: &[(u32, u16, Option<&str>, Rf64)] = &[
            (44100, 2, None, Rf64::Never),
            (48000, 1, Some("Captare"), Rf64::Never),
            (48000, 2, Some("Captare 0.2"), Rf64::Never),
            (96000, 2, None, Rf64::Never),
            (48000, 6, Some("Captare"), Rf64::Never),
            (44100, 2, None, Rf64::Auto),
            (22050, 2, None, Rf64::Always),
        ];
        for (k, &(rate, ch, sw, rf64)) in cases.iter().enumerate() {
            let s = noise(rate as usize / 7 * ch as usize, k as u32);
            let raw = dir.path().join(format!("in{k}.raw"));
            std::fs::write(&raw, s.iter().flat_map(|v| v.to_le_bytes()).collect::<Vec<_>>()).unwrap();
            let refp = dir.path().join(format!("ref{k}.wav"));
            let layout = match ch {
                1 => "mono",
                2 => "stereo",
                6 => "5.1",
                _ => unreachable!(),
            };
            let mut args: Vec<String> = vec!["-f", "s16le", "-ar", &rate.to_string(), "-ch_layout", layout, "-i"]
                .into_iter()
                .map(String::from)
                .collect();
            args.push(raw.to_string_lossy().into());
            args.extend(["-c:a", "pcm_s16le", "-fflags", "+bitexact"].map(String::from));
            if let Some(sw) = sw {
                args.extend(["-metadata".to_string(), format!("ISFT={sw}")]);
            }
            let rf = match rf64 {
                Rf64::Never => "never",
                Rf64::Auto => "auto",
                Rf64::Always => "always",
            };
            args.extend(["-rf64", rf, "-f", "wav"].map(String::from));
            args.push(refp.to_string_lossy().into());
            tf::run(&ff, &args);
            let want = std::fs::read(&refp).unwrap();
            let mut o = WavOptions::new(ch);
            o.software = sw.map(String::from);
            o.rf64 = rf64;
            let got = ours(rate, ch, &s, o);
            assert!(got == want, "case {k} ({rate} Hz, {ch} ch, {sw:?}, {rf64:?}) differs from ffmpeg");

            // ffmpeg reads ours cleanly and decodes the same samples.
            let p = dir.path().join(format!("ours{k}.wav"));
            std::fs::write(&p, &got).unwrap();
            let pcm = tf::decode(&ff, &p, "s16le");
            assert_eq!(pcm, s.iter().flat_map(|v| v.to_le_bytes()).collect::<Vec<_>>(), "case {k} decode");
        }

        // Float input: swresample's conversion (ties, clipping) gives the same file.
        let mut x = 7u32;
        let f: Vec<f32> = (0..48000 * 2)
            .map(|i| match i % 11 {
                0 => (i as f32 / 4.0).round() / 32768.0 + 0.5 / 32768.0, // exact halves
                1 => 1.5,
                2 => -1.25,
                _ => {
                    x = x.wrapping_mul(1664525).wrapping_add(1013904223);
                    (x as i32 as f64 / 2147483648.0) as f32
                }
            })
            .collect();
        let raw = dir.path().join("f.raw");
        std::fs::write(&raw, f.iter().flat_map(|v| v.to_le_bytes()).collect::<Vec<_>>()).unwrap();
        let refp = dir.path().join("f.wav");
        let (raw_s, ref_s) = (raw.to_string_lossy().into_owned(), refp.to_string_lossy().into_owned());
        tf::run(&ff, &["-f", "f32le", "-ar", "48000", "-ch_layout", "stereo", "-i", &raw_s, "-c:a", "pcm_s16le", "-fflags", "+bitexact", "-f", "wav", &ref_s]);
        let mut o = WavOptions::new(2);
        o.software = None;
        let mut w = WavWriter::with_options(Cursor::new(Vec::new()), 48000, 2, o).unwrap();
        w.write_samples_f32(&f).unwrap();
        assert!(w.finish().unwrap().into_inner() == std::fs::read(&refp).unwrap(), "float input differs from ffmpeg");
    }
}
