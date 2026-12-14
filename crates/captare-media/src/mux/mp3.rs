//! MP3 file writer (what `ffmpeg -c:a libmp3lame -q:a 2 -f mp3` wrote): the container side
//! only, the frames come from the LAME encoder.
//!
//! Follows FFmpeg's libavformat/mp3enc.c (the ID3v2.4 header, the Xing/Info + LAME tag frame
//! written first and filled in at the end: frame count, byte count, TOC, encoder delay and
//! padding, CRCs; no ID3v1), libavformat/id3v2enc.c (the tag and its TSSE frame) and
//! libavcodec/mpegaudiodecheader.[ch] (frame headers). Rust port of FFmpeg
//! (LGPL-2.1-or-later), see NOTICE.
//!
//! Byte-for-byte FFmpeg's output given the same strings (see [`Mp3Options`]), with two
//! deliberate differences in corner cases where FFmpeg writes a wrong gapless value: the
//! encoder delay is written as given, where FFmpeg derives it from the first packet's skip
//! count and comes out short when the delay is longer than a frame (MPEG-2/2.5 rates, 24 kHz
//! and below); and the end padding is written even when it equals exactly the decoder delay
//! (529 samples), where FFmpeg writes 0.

use std::io::{Seek, SeekFrom, Write};

use anyhow::{Result, bail};

/// Sample rates of MPEG-1 (MPEG-2 halves them, MPEG-2.5 quarters them).
const FREQ_TAB: [u32; 3] = [44100, 48000, 32000];

/// Layer III bitrates in kbit/s: `[lsf][index]` (MPEG-1, then MPEG-2/2.5).
const BITRATE_TAB: [[u32; 15]; 2] = [
    [0, 32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320],
    [0, 8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160],
];

/// Layer I/II bitrates (for parsing only).
const BITRATE_TAB_L12: [[[u32; 15]; 2]; 2] = [
    [
        [0, 32, 64, 96, 128, 160, 192, 224, 256, 288, 320, 352, 384, 416, 448],
        [0, 32, 48, 56, 64, 80, 96, 112, 128, 144, 160, 176, 192, 224, 256],
    ],
    [
        [0, 32, 48, 56, 64, 80, 96, 112, 128, 144, 160, 176, 192, 224, 256],
        [0, 8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160],
    ],
];

const XING_TOC_SIZE: usize = 100;
const XING_NUM_BAGS: usize = 400;
/// Size of the Xing/LAME data, starting from the "Xing" tag.
const XING_SIZE: usize = 156;

/// A decoded MPEG audio frame header (`MPADecodeHeader`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MpaHeader {
    /// 1, 2 or 3.
    pub layer: u8,
    /// True for MPEG-2 and MPEG-2.5.
    pub lsf: bool,
    pub mpeg25: bool,
    pub sample_rate: u32,
    /// 0 for free format.
    pub bit_rate: u32,
    pub bitrate_index: u8,
    pub padding: bool,
    pub error_protection: bool,
    /// 0 stereo, 1 joint stereo, 2 dual channel, 3 mono.
    pub mode: u8,
    pub channels: u16,
    /// Bytes in the frame including the header; 0 for free format.
    pub frame_size: usize,
}

impl MpaHeader {
    /// `ff_mpegaudio_decode_header`; `None` when it is not a valid header.
    pub fn parse(h: u32) -> Option<MpaHeader> {
        // ff_mpa_check_header
        if h & 0xFFE0_0000 != 0xFFE0_0000
            || h & (3 << 19) == 1 << 19
            || h & (3 << 17) == 0
            || h & (0xF << 12) == 0xF << 12
            || h & (3 << 10) == 3 << 10
        {
            return None;
        }
        let (lsf, mpeg25) = if h & (1 << 20) != 0 { (h & (1 << 19) == 0, false) } else { (true, true) };
        let layer = 4 - ((h >> 17) & 3) as u8;
        let sample_rate = FREQ_TAB[((h >> 10) & 3) as usize] >> (lsf as u32 + mpeg25 as u32);
        let bitrate_index = ((h >> 12) & 0xF) as u8;
        let padding = (h >> 9) & 1 == 1;
        let mode = ((h >> 6) & 3) as u8;
        let kbps = match layer {
            3 => BITRATE_TAB[lsf as usize][bitrate_index as usize],
            l => BITRATE_TAB_L12[lsf as usize][l as usize - 1][bitrate_index as usize],
        };
        let frame_size = if bitrate_index == 0 {
            0
        } else {
            match layer {
                1 => ((kbps * 12000 / sample_rate) as usize + padding as usize) * 4,
                2 => (kbps * 144000 / sample_rate) as usize + padding as usize,
                _ => (kbps * 144000 / (sample_rate << lsf as u32)) as usize + padding as usize,
            }
        };
        Some(MpaHeader {
            layer,
            lsf,
            mpeg25,
            sample_rate,
            bit_rate: kbps * 1000,
            bitrate_index,
            padding,
            error_protection: (h >> 16) & 1 == 0,
            mode,
            channels: if mode == 3 { 1 } else { 2 },
            frame_size,
        })
    }

    /// Samples per channel in the frame.
    pub fn samples(&self) -> u32 {
        match self.layer {
            1 => 384,
            2 => 1152,
            _ if self.lsf => 576,
            _ => 1152,
        }
    }
}

/// Options of [`Mp3Writer::with_options`].
#[derive(Debug, Clone, PartialEq)]
pub struct Mp3Options {
    /// Write the ID3v2.4 header (FFmpeg's default; `-id3v2_version 0` turns it off).
    pub id3v2: bool,
    /// The ID3v2 `TSSE` (encoding software) text; `None` writes the tag without frames (what
    /// ffmpeg does with `-fflags +bitexact`). ffmpeg wrote "Lavf...".
    pub software: Option<String>,
    /// The LAME tag's 9-byte encoder string. Decoders only honour the delay and padding when it
    /// starts with "LAME" (or FFmpeg's "Lavf"/"Lavc"), so keep that prefix. ffmpeg wrote
    /// "Lavf lame" for libmp3lame.
    pub encoder_tag: String,
    /// The stream's nominal bitrate in bit/s (0 for VBR, what `-q:a` gives); picks the Xing
    /// frame's size as FFmpeg does.
    pub bit_rate: u32,
    /// Write the Xing/Info + LAME tag frame (FFmpeg's `-write_xing`, on by default).
    pub write_xing: bool,
}

impl Default for Mp3Options {
    fn default() -> Mp3Options {
        Mp3Options { id3v2: true, software: Some("Captare".into()), encoder_tag: "LAME".into(), bit_rate: 0, write_xing: true }
    }
}

/// Writes an MP3 file from encoded frames. Call [`Mp3Writer::finish_with_samples`] (or
/// [`Mp3Writer::finish`]) at the end: it fills in the Xing/LAME frame.
pub struct Mp3Writer<W: Write + Seek> {
    w: W,
    encoder_delay: u32,
    // The Xing/LAME frame, when written.
    xing_frame: Vec<u8>,
    xing_frame_offset: u64,
    xing_offset: usize,
    xing_header: Option<MpaHeader>,
    first_frame: Option<u32>,
    audio_crc: u16,
    audio_size: u32,
    frames: u32,
    size: u32,
    want: u32,
    seen: u32,
    pos: usize,
    bag: Vec<u64>,
    initial_bitrate: u32,
    has_variable_bitrate: bool,
    samples_per_frame: u32,
}

impl<W: Write + Seek> Mp3Writer<W> {
    /// A writer with the default options. `encoder_delay` is LAME's (`lame_get_encoder_delay`,
    /// 576 for its usual settings): the samples of padding before the input starts.
    pub fn new(w: W, sample_rate: u32, channels: u16, encoder_delay: u32) -> Result<Mp3Writer<W>> {
        Mp3Writer::with_options(w, sample_rate, channels, encoder_delay, Mp3Options::default())
    }

    /// Writes the ID3v2 tag and the empty Xing/LAME frame.
    pub fn with_options(mut w: W, sample_rate: u32, channels: u16, encoder_delay: u32, opts: Mp3Options) -> Result<Mp3Writer<W>> {
        if opts.encoder_tag.len() > 9 {
            bail!("MP3: the LAME tag encoder string {:?} is longer than 9 bytes", opts.encoder_tag);
        }
        if opts.id3v2 {
            w.write_all(&id3v2_tag(opts.software.as_deref()))?;
        }
        let mut me = Mp3Writer {
            xing_frame_offset: 0,
            w,
            encoder_delay,
            xing_frame: Vec::new(),
            xing_offset: 0,
            xing_header: None,
            first_frame: None,
            audio_crc: 0,
            audio_size: 0,
            frames: 0,
            size: 0,
            want: 1,
            seen: 0,
            pos: 0,
            bag: vec![0; XING_NUM_BAGS],
            initial_bitrate: 0,
            has_variable_bitrate: false,
            samples_per_frame: if sample_rate > 24000 { 1152 } else { 576 },
        };
        if opts.write_xing {
            me.write_xing(sample_rate, channels, &opts)?;
        }
        Ok(me)
    }

    /// `mp3_write_xing`: the placeholder Xing/LAME frame.
    fn write_xing(&mut self, sample_rate: u32, channels: u16, opts: &Mp3Options) -> Result<()> {
        let Some((srate_idx, ver)) = FREQ_TAB.iter().enumerate().find_map(|(i, &f)| {
            if sample_rate == f {
                Some((i as u32, 3u32))
            } else if sample_rate == f / 2 {
                Some((i as u32, 2))
            } else if sample_rate == f / 4 {
                Some((i as u32, 0))
            } else {
                None
            }
        }) else {
            log::warn!("MP3: unsupported sample rate {sample_rate}, not writing a Xing header");
            return Ok(());
        };
        let mode = match channels {
            1 => 3u32,
            2 => 0,
            _ => {
                log::warn!("MP3: unsupported number of channels {channels}, not writing a Xing header");
                return Ok(());
            }
        };
        let mut header: u32 = 0xFF << 24;
        header |= ((0x7 << 5) | (ver << 3) | (0x1 << 1) | 0x1) << 16; // layer 3, no CRC
        header |= (srate_idx << 2) << 8;
        header |= mode << 6;

        let tab = &BITRATE_TAB[(ver != 3) as usize];
        let mut best = 1;
        let mut best_err = u32::MAX;
        for (idx, &kbps) in tab.iter().enumerate().skip(1) {
            let err = (kbps * 1000).abs_diff(opts.bit_rate);
            if err < best_err {
                best_err = err;
                best = idx as u32;
            }
        }
        let mut idx = best;
        let hdr = loop {
            if idx == 15 {
                return Ok(());
            }
            let h = header | (idx << 12);
            let hdr = MpaHeader::parse(h).expect("valid Xing header");
            let off = [[32, 17], [17, 9]][hdr.lsf as usize][(hdr.channels == 1) as usize] + 4;
            if off + XING_SIZE <= hdr.frame_size {
                header = h;
                self.xing_offset = off;
                break hdr;
            }
            idx += 1;
        };
        let mut f = Vec::with_capacity(hdr.frame_size);
        f.extend_from_slice(&header.to_be_bytes());
        f.resize(self.xing_offset, 0);
        f.extend_from_slice(b"Xing");
        f.extend_from_slice(&0x0Fu32.to_be_bytes()); // frames, size, TOC, VBR scale
        f.extend_from_slice(&[0; 8]); // frames, size
        f.extend((0..XING_TOC_SIZE).map(|i| (255 * i / XING_TOC_SIZE) as u8));
        f.extend_from_slice(&[0; 4]); // VBR quality
        let mut enc = [0u8; 9];
        enc[..opts.encoder_tag.len()].copy_from_slice(opts.encoder_tag.as_bytes());
        f.extend_from_slice(&enc);
        // Revision/VBR method, lowpass, replay gain (8), flags, ABR bitrate, delay/padding (3),
        // misc, mp3gain, preset (2), music length (4), music CRC (2), tag CRC (2).
        f.extend_from_slice(&[0; 1 + 1 + 8 + 1 + 1 + 3 + 1 + 1 + 2 + 4 + 2 + 2]);
        f.resize(hdr.frame_size, 0);
        self.size = hdr.frame_size as u32;
        self.want = 1;
        self.seen = 0;
        self.pos = 0;
        self.xing_frame_offset = self.w.stream_position()?;
        self.w.write_all(&f)?;
        self.audio_size = f.len() as u32;
        self.xing_frame = f;
        self.xing_header = Some(hdr);
        self.samples_per_frame = hdr.samples();
        Ok(())
    }

    /// `mp3_xing_add_frame` (after LAME's VbrTag.c).
    fn xing_add_frame(&mut self, len: usize) {
        self.frames = self.frames.wrapping_add(1);
        self.seen += 1;
        self.size = self.size.wrapping_add(len as u32);
        if self.want == self.seen {
            self.bag[self.pos] = self.size as u64;
            self.pos += 1;
            if self.pos == XING_NUM_BAGS {
                // Halve the table, keeping every second bag.
                for i in (1..XING_NUM_BAGS).step_by(2) {
                    self.bag[i >> 1] = self.bag[i];
                }
                self.want *= 2;
                self.pos = XING_NUM_BAGS / 2;
            }
            self.seen = 0;
        }
    }

    /// Appends one encoded frame (header included).
    pub fn write_frame(&mut self, data: &[u8]) -> Result<()> {
        if data.len() >= 4 {
            let h = u32::from_be_bytes(data[..4].try_into().unwrap());
            if let Some(hdr) = MpaHeader::parse(h) {
                if self.initial_bitrate == 0 {
                    self.initial_bitrate = hdr.bit_rate;
                }
                if hdr.bit_rate == 0 || self.initial_bitrate != hdr.bit_rate {
                    self.has_variable_bitrate = true;
                }
                if let Some(x) = self.xing_header
                    && self.first_frame.is_none()
                {
                    if hdr.layer != x.layer || hdr.sample_rate != x.sample_rate || hdr.channels != x.channels {
                        bail!(
                            "MP3: the first frame (layer {}, {} Hz, {} channels) does not match the stream (layer {}, {} Hz, {} channels)",
                            hdr.layer,
                            hdr.sample_rate,
                            hdr.channels,
                            x.layer,
                            x.sample_rate,
                            x.channels
                        );
                    }
                    self.first_frame = Some(h);
                }
            } else {
                log::warn!("MP3: frame of {} bytes (starting {h:08X}) is invalid, writing it anyway", data.len());
            }
            if self.xing_offset != 0 {
                self.xing_add_frame(data.len());
                self.audio_size = self.audio_size.wrapping_add(data.len() as u32);
                self.audio_crc = crc16_arc(self.audio_crc, data);
            }
        }
        self.w.write_all(data)?;
        Ok(())
    }

    /// Frames written so far.
    pub fn frames(&self) -> u32 {
        self.frames
    }

    /// Finishes with the input's length (samples per channel) known: the LAME tag gets the
    /// end padding (frames x samples per frame - delay - `samples`), so players play exactly
    /// the input.
    pub fn finish_with_samples(self, samples: u64) -> Result<W> {
        let total = self.frames as u64 * self.samples_per_frame as u64;
        let padding = total.saturating_sub(self.encoder_delay as u64 + samples);
        self.finish_inner(Some(padding))
    }

    /// Finishes without an end padding (players then play the encoder's padding at the end).
    pub fn finish(self) -> Result<W> {
        self.finish_inner(None)
    }

    /// `mp3_update_xing`. Returns the writer at the end of the file.
    fn finish_inner(mut self, padding: Option<u64>) -> Result<W> {
        if self.xing_offset == 0 {
            self.w.flush()?;
            return Ok(self.w);
        }
        let xo = self.xing_offset;
        let xing = self.xing_header.unwrap();
        let f = &mut self.xing_frame;
        if !self.has_variable_bitrate {
            f[xo..xo + 4].copy_from_slice(b"Info");
        }
        if let Some(first) = self.first_frame {
            // The first frame's header with the Xing frame's CRC flag, bitrate and padding.
            let keep = !((1u32 << 16) | (0xF << 12) | (1 << 9));
            let x = u32::from_be_bytes(f[..4].try_into().unwrap());
            let mut h = (first & keep) | (x & !keep);
            if xing.padding {
                h |= 1 << 9;
            }
            f[..4].copy_from_slice(&h.to_be_bytes());
        }
        f[xo + 8..xo + 12].copy_from_slice(&self.frames.to_be_bytes());
        f[xo + 12..xo + 16].copy_from_slice(&self.size.to_be_bytes());
        f[xo + 16] = 0;
        for i in 1..XING_TOC_SIZE {
            let j = i * self.pos / XING_TOC_SIZE;
            let seek_point = if self.size == 0 { 0 } else { 256 * self.bag[j] / self.size as u64 };
            f[xo + 16 + i] = seek_point.min(255) as u8;
        }
        let mut delay = self.encoder_delay as u64;
        let mut padding = padding.unwrap_or(0);
        if delay >= 1 << 12 {
            delay = (1 << 12) - 1;
            log::warn!("MP3: too many samples of initial padding");
        }
        if padding >= 1 << 12 {
            padding = (1 << 12) - 1;
            log::warn!("MP3: too many samples of trailing padding");
        }
        let v = ((delay << 12) + padding) as u32;
        f[xo + 141..xo + 144].copy_from_slice(&v.to_be_bytes()[1..]);
        f[xo + XING_SIZE - 8..xo + XING_SIZE - 4].copy_from_slice(&self.audio_size.to_be_bytes());
        f[xo + XING_SIZE - 4..xo + XING_SIZE - 2].copy_from_slice(&self.audio_crc.to_be_bytes());
        // Over the first 190 bytes, as LAME defines it; a smaller frame (MPEG-1 mono at low
        // bitrates) is taken as zero-extended, as FFmpeg's zero-padded buffer gives.
        let n = f.len().min(190);
        let tag_crc = crc16_arc(crc16_arc(0, &f[..n]), &[0; 190][..190 - n]);
        f[xo + XING_SIZE - 2..xo + XING_SIZE].copy_from_slice(&tag_crc.to_be_bytes());
        let end = self.w.stream_position()?;
        self.w.seek(SeekFrom::Start(self.xing_frame_offset))?;
        self.w.write_all(&self.xing_frame)?;
        self.w.seek(SeekFrom::Start(end))?;
        self.w.flush()?;
        Ok(self.w)
    }
}

/// The ID3v2.4 tag FFmpeg writes: a TSSE frame when there is a software string, then 10 bytes
/// of padding.
fn id3v2_tag(software: Option<&str>) -> Vec<u8> {
    let mut frames = Vec::new();
    if let Some(sw) = software.filter(|s| !s.is_empty()) {
        // Text frame: encoding 3 (UTF-8), the string, its terminating NUL.
        let len = 1 + sw.len() + 1;
        frames.extend_from_slice(b"TSSE");
        frames.extend_from_slice(&synchsafe(len as u32));
        frames.extend_from_slice(&[0, 0]);
        frames.push(3);
        frames.extend_from_slice(sw.as_bytes());
        frames.push(0);
    }
    frames.extend_from_slice(&[0; 10]);
    let mut t = Vec::with_capacity(10 + frames.len());
    t.extend_from_slice(b"ID3\x04\x00\x00");
    t.extend_from_slice(&synchsafe(frames.len() as u32));
    t.extend_from_slice(&frames);
    t
}

fn synchsafe(n: u32) -> [u8; 4] {
    [(n >> 21 & 0x7F) as u8, (n >> 14 & 0x7F) as u8, (n >> 7 & 0x7F) as u8, (n & 0x7F) as u8]
}

/// CRC-16 with the reflected polynomial 0xA001, as FFmpeg's `AV_CRC_16_ANSI_LE` (CRC-16/ARC
/// without a final xor), which the LAME tag uses.
fn crc16_arc(crc: u16, data: &[u8]) -> u16 {
    static TABLE: std::sync::OnceLock<[u16; 256]> = std::sync::OnceLock::new();
    let t = TABLE.get_or_init(|| {
        let mut t = [0u16; 256];
        for (i, e) in t.iter_mut().enumerate() {
            let mut c = i as u16;
            for _ in 0..8 {
                c = if c & 1 != 0 { (c >> 1) ^ 0xA001 } else { c >> 1 };
            }
            *e = c;
        }
        t
    });
    data.iter().fold(crc, |c, &b| t[((c as u8) ^ b) as usize] ^ (c >> 8))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mux::wav::test_ffmpeg as tf;
    use std::io::Cursor;

    #[test]
    fn mp3_crc16_known_value() {
        assert_eq!(crc16_arc(0, b"123456789"), 0xBB3D);
    }

    #[test]
    fn mp3_header_parse() {
        let h = MpaHeader::parse(0xFFFB_9064).unwrap(); // MPEG-1 L3 128k 44.1k joint stereo
        assert_eq!((h.layer, h.lsf, h.sample_rate, h.bit_rate, h.frame_size, h.samples()), (3, false, 44100, 128000, 417, 1152));
        let h = MpaHeader::parse(0xFFF3_80C4).unwrap(); // MPEG-2 L3 64k 22.05k mono
        assert_eq!((h.lsf, h.sample_rate, h.bit_rate, h.channels, h.samples()), (true, 22050, 64000, 1, 576));
        assert!(MpaHeader::parse(0xFFFB_F064).is_none());
    }

    struct RefMp3 {
        software: Option<String>,
        encoder_tag: String,
        delay: u32,
        padding: u32,
        frames: Vec<Vec<u8>>,
    }

    /// Splits an ffmpeg-made MP3 into its ID3 TSSE text, LAME tag fields and audio frames.
    fn read_mp3(b: &[u8]) -> RefMp3 {
        assert_eq!(&b[..3], b"ID3");
        let size = b[6..10].iter().fold(0usize, |a, &x| (a << 7) | x as usize);
        let tag = &b[10..10 + size];
        let mut software = None;
        if &tag[..4] == b"TSSE" {
            let l = tag[4..8].iter().fold(0usize, |a, &x| (a << 7) | x as usize);
            software = Some(String::from_utf8(tag[11..10 + l - 1].to_vec()).unwrap());
        }
        let mut i = 10 + size;
        let mut frames = Vec::new();
        while i + 4 <= b.len() {
            let h = MpaHeader::parse(u32::from_be_bytes(b[i..i + 4].try_into().unwrap())).expect("frame header");
            frames.push(b[i..i + h.frame_size].to_vec());
            i += h.frame_size;
        }
        assert_eq!(i, b.len());
        let x = frames.remove(0);
        let h = MpaHeader::parse(u32::from_be_bytes(x[..4].try_into().unwrap())).unwrap();
        let xo = [[32, 17], [17, 9]][h.lsf as usize][(h.channels == 1) as usize] + 4;
        assert!(&x[xo..xo + 4] == b"Xing" || &x[xo..xo + 4] == b"Info");
        let enc = &x[xo + 120..xo + 129];
        let encoder_tag = String::from_utf8(enc.iter().copied().take_while(|&c| c != 0).collect()).unwrap();
        let v = u32::from_be_bytes([0, x[xo + 141], x[xo + 142], x[xo + 143]]);
        RefMp3 { software, encoder_tag, delay: v >> 12, padding: v & 4095, frames }
    }

    fn remux_case(ff: &std::path::Path, dir: &std::path::Path, name: &str, source: &str, extra: &[&str], bitexact: bool, bit_rate: u32) {
        let refp = dir.join(format!("{name}.mp3"));
        let ref_s = refp.to_string_lossy().into_owned();
        let mut args: Vec<&str> = vec!["-f", "lavfi", "-i", source];
        args.extend_from_slice(extra);
        args.extend_from_slice(&["-c:a", "libmp3lame"]);
        if bit_rate == 0 {
            args.extend_from_slice(&["-q:a", "2"]);
        } else {
            args.extend_from_slice(&["-b:a", "128k"]);
        }
        if bitexact {
            args.extend_from_slice(&["-fflags", "+bitexact", "-flags:a", "+bitexact"]);
        }
        args.extend_from_slice(&["-f", "mp3", &ref_s]);
        tf::run(ff, &args);
        let want = std::fs::read(&refp).unwrap();
        let r = read_mp3(&want);
        let first = MpaHeader::parse(u32::from_be_bytes(r.frames[0][..4].try_into().unwrap())).unwrap();
        let spf = first.samples() as u64;
        let samples = r.frames.len() as u64 * spf - r.delay as u64 - r.padding as u64;
        let opts = Mp3Options { software: r.software.clone(), encoder_tag: r.encoder_tag.clone(), bit_rate, ..Default::default() };
        let mut w = Mp3Writer::with_options(Cursor::new(Vec::new()), first.sample_rate, first.channels, r.delay, opts).unwrap();
        for f in &r.frames {
            w.write_frame(f).unwrap();
        }
        let got = w.finish_with_samples(samples).unwrap().into_inner();
        assert!(got == want, "{name}: bytes differ from ffmpeg's");

        // Decoded with ffmpeg: the same samples (delay and padding trimmed alike), the same
        // duration, no complaints; also with Captare's own strings.
        let ours = dir.join(format!("{name}-ours.mp3"));
        std::fs::write(&ours, &got).unwrap();
        let mut w = Mp3Writer::new(Cursor::new(Vec::new()), first.sample_rate, first.channels, r.delay).unwrap();
        for f in &r.frames {
            w.write_frame(f).unwrap();
        }
        let ours2 = dir.join(format!("{name}-ours2.mp3"));
        std::fs::write(&ours2, w.finish_with_samples(samples).unwrap().into_inner()).unwrap();
        let a = tf::decode(ff, &refp, "s16le");
        assert_eq!(a.len() as u64, samples * first.channels as u64 * 2, "{name}: ffmpeg's own length");
        assert!(tf::decode(ff, &ours, "s16le") == a, "{name}: decoded samples differ");
        assert!(tf::decode(ff, &ours2, "s16le") == a, "{name}: decoded samples differ (Captare strings)");
        let d = tf::duration(ff, &refp);
        assert_eq!(tf::duration(ff, &ours2), d, "{name}: duration");
        let err = tf::run(ff, &["-i", &ours2.to_string_lossy(), "-f", "null", "-"]);
        assert!(err.trim().is_empty(), "{name}: ffmpeg -f null printed {err}");
    }

    #[test]
    fn mp3_matches_ffmpeg() {
        let Some(ff) = tf::ffmpeg() else { return };
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        remux_case(&ff, d, "sine", "sine=f=440:d=3.3", &["-ac", "2"], true, 0);
        remux_case(&ff, d, "noise48", "anoisesrc=d=2.71:c=pink:r=48000:a=0.5", &["-ac", "2"], true, 0);
        remux_case(&ff, d, "mono32", "sine=f=1000:d=1.234:sample_rate=32000", &[], true, 0);
        // Without bitexact: the TSSE frame ffmpeg writes.
        remux_case(&ff, d, "tsse", "sine=f=330:d=2", &["-ac", "2"], false, 0);
        // CBR: an "Info" frame sized for the nominal bitrate.
        remux_case(&ff, d, "cbr", "anoisesrc=d=2:r=44100", &["-ac", "2"], true, 128000);
        // Long enough for the TOC bags to be halved (over 400 frames).
        remux_case(&ff, d, "long", "anoisesrc=d=31:r=44100:a=0.3", &["-ac", "2"], true, 0);
    }

    /// At MPEG-2 rates ffmpeg writes a short delay (47 for LAME's 576: it takes it from the
    /// first packet's skip count, capped at one 576-sample frame); ours plays exactly the input.
    #[test]
    fn mp3_mpeg2_rate_delay() {
        let Some(ff) = tf::ffmpeg() else { return };
        let dir = tempfile::tempdir().unwrap();
        let refp = dir.path().join("l.mp3");
        let ref_s = refp.to_string_lossy().into_owned();
        tf::run(&ff, &["-f", "lavfi", "-i", "sine=d=1:sample_rate=22050", "-c:a", "libmp3lame", "-q:a", "2", "-fflags", "+bitexact", "-f", "mp3", &ref_s]);
        let r = read_mp3(&std::fs::read(&refp).unwrap());
        let mut w = Mp3Writer::new(Cursor::new(Vec::new()), 22050, 1, 576).unwrap();
        for f in &r.frames {
            w.write_frame(f).unwrap();
        }
        let ours = dir.path().join("ours.mp3");
        std::fs::write(&ours, w.finish_with_samples(22050).unwrap().into_inner()).unwrap();
        assert_eq!(tf::decode(&ff, &ours, "s16le").len(), 22050 * 2);
    }
}
