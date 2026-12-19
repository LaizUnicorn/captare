//! Ogg Opus writer (what `ffmpeg -c:a libopus -f opus` wrote): the container side only, the
//! packets come from the Opus encoder.
//!
//! Follows FFmpeg's libavformat/oggenc.c (page building and flushing, granule positions,
//! OpusHead/OpusTags pages, the bitexact serial number, end-of-stream page) and
//! libavformat/vorbiscomment.c (the OpusTags body). Rust port of FFmpeg (LGPL-2.1-or-later),
//! see NOTICE.
//!
//! Granule positions are FFmpeg's: a packet's granule is the sum of the durations of all
//! packets up to and including it, which counts the encoder's pre-skip (the first packets
//! carry the encoder's initial padding). For players to trim the padding at the end, the last
//! packet's duration must count only the real samples left, as FFmpeg's encoders report it;
//! or call [`OggOpusWriter::finish_with_samples`] with the input length. The serial number
//! is always FFmpeg's deterministic (bitexact) one unless given, so the same input gives the
//! same file.

use std::collections::VecDeque;
use std::io::Write;

use anyhow::{Result, bail};

use crate::types::{Rational, rescale_q};

const MAX_PAGE_SIZE: usize = 65025;

/// The Ogg page checksum: CRC-32 with polynomial 0x04C11DB7, MSB first, initial value 0 and
/// no final xor (not zlib's CRC-32).
pub fn ogg_crc(crc: u32, data: &[u8]) -> u32 {
    static TABLE: std::sync::OnceLock<[u32; 256]> = std::sync::OnceLock::new();
    let t = TABLE.get_or_init(|| {
        let mut t = [0u32; 256];
        for (i, e) in t.iter_mut().enumerate() {
            let mut c = (i as u32) << 24;
            for _ in 0..8 {
                c = if c & 0x8000_0000 != 0 { (c << 1) ^ 0x04C1_1DB7 } else { c << 1 };
            }
            *e = c;
        }
        t
    });
    data.iter().fold(crc, |c, &b| (c << 8) ^ t[((c >> 24) as u8 ^ b) as usize])
}

/// Samples (at 48 kHz) in an Opus packet, from its TOC byte (RFC 6716 section 3.1); `None`
/// for a malformed packet.
pub fn opus_packet_samples(data: &[u8]) -> Option<u32> {
    let toc = *data.first()?;
    let config = toc >> 3;
    let frame = match config {
        0..=11 => [480, 960, 1920, 2880][(config & 3) as usize],
        12..=15 => [480, 960][(config & 1) as usize],
        _ => [120, 240, 480, 960][(config & 3) as usize],
    };
    let count = match toc & 3 {
        0 => 1,
        1 | 2 => 2,
        _ => (*data.get(1)? & 0x3F) as u32,
    };
    let n = frame * count;
    // At most 120 ms per packet.
    (count > 0 && n <= 5760).then_some(n)
}

/// Options of [`OggOpusWriter::with_options`].
#[derive(Debug, Clone, PartialEq)]
pub struct OggOpusOptions {
    /// The OpusTags vendor string (ffmpeg wrote "Lavf..." there, "ffmpeg" under bitexact).
    pub vendor: String,
    /// OpusTags comments, `KEY=value`, in order.
    pub comments: Vec<(String, String)>,
    /// The stream serial number; `None` derives FFmpeg's bitexact one from the headers.
    pub serial: Option<u32>,
    /// Preferred page duration in microseconds (FFmpeg's `-page_duration`, default 1 s);
    /// 0 fills pages up to 255 segments.
    pub page_duration_us: i64,
}

impl Default for OggOpusOptions {
    fn default() -> OggOpusOptions {
        OggOpusOptions { vendor: "Captare".into(), comments: Vec::new(), serial: None, page_duration_us: 1_000_000 }
    }
}

#[derive(Clone)]
struct Page {
    granule: i64,
    flags: u8,
    segments: Vec<u8>,
    data: Vec<u8>,
}

impl Page {
    fn new() -> Page {
        Page { granule: -1, flags: 0, segments: Vec::with_capacity(255), data: Vec::new() }
    }
}

/// Writes an Ogg Opus stream. Pages go out as they fill (one is held back so the last can be
/// marked end-of-stream); call [`OggOpusWriter::finish`] at the end.
pub struct OggOpusWriter<W: Write> {
    w: W,
    serial: u32,
    page_counter: u32,
    pre_skip: i64,
    pref_duration: i64,
    page: Page,
    /// FFmpeg's `page.start_granule`; `None` is AV_NOPTS_VALUE.
    start_granule: Option<i64>,
    /// Pages built but not written yet.
    pending: VecDeque<Page>,
    /// Granule after the last packet (the running sum of durations).
    granule: i64,
    packets: u64,
}

impl<W: Write> OggOpusWriter<W> {
    /// A writer with the default options; `opus_head` is the encoder's OpusHead (RFC 7845),
    /// whose pre-skip and input sample rate it carries. Writes the two header pages.
    pub fn new(w: W, opus_head: &[u8]) -> Result<OggOpusWriter<W>> {
        OggOpusWriter::with_options(w, opus_head, OggOpusOptions::default())
    }

    pub fn with_options(w: W, opus_head: &[u8], opts: OggOpusOptions) -> Result<OggOpusWriter<W>> {
        if opus_head.len() < 19 || &opus_head[..8] != b"OpusHead" {
            bail!("Ogg Opus: the extradata is not an OpusHead");
        }
        let pre_skip = u16::from_le_bytes([opus_head[10], opus_head[11]]) as i64;
        let tags = opus_tags(&opts.vendor, &opts.comments);
        // ogg_bitexact_serial: av_crc over the header packets, which with FFmpeg's table
        // layout is the byte-swapped Ogg CRC.
        let serial = opts.serial.unwrap_or_else(|| ogg_crc(ogg_crc(0, opus_head), &tags).swap_bytes());
        let mut me = OggOpusWriter {
            w,
            serial,
            page_counter: 0,
            pre_skip,
            pref_duration: opts.page_duration_us,
            page: Page::new(),
            start_granule: Some(0),
            pending: VecDeque::new(),
            granule: 0,
            packets: 0,
        };
        // ogg_write_header
        me.buffer_data(opus_head, 0, true);
        me.page.flags |= 2; // beginning of stream
        me.buffer_page();
        me.buffer_data(&tags, 0, true);
        me.buffer_page();
        me.start_granule = None;
        me.write_pages(2)?;
        Ok(me)
    }

    /// The pre-skip from the OpusHead, in 48 kHz samples.
    pub fn pre_skip(&self) -> u32 {
        self.pre_skip as u32
    }

    /// The stream's serial number.
    pub fn serial(&self) -> u32 {
        self.serial
    }

    /// Appends one packet lasting `duration` samples at 48 kHz (see the module notes about the
    /// first and last packets; [`opus_packet_samples`] gives a packet's coded length).
    pub fn write_packet(&mut self, data: &[u8], duration: u32) -> Result<()> {
        if data.is_empty() {
            return Ok(());
        }
        self.write_packet_at(self.granule - self.pre_skip, data, duration)
    }

    /// The same, at a time of its own (the sound may start late).
    pub fn write_packet_at(&mut self, pts: i64, data: &[u8], duration: u32) -> Result<()> {
        let granule = pts + self.pre_skip + duration as i64;
        if self.start_granule.is_none() {
            self.start_granule = Some(pts);
        }
        self.buffer_data(data, granule, false);
        self.write_pages(0)?;
        self.granule = granule;
        self.packets += 1;
        Ok(())
    }

    /// `ogg_write_trailer`: writes what is left, the last page marked end-of-stream. Returns the
    /// writer.
    pub fn finish(mut self) -> Result<W> {
        if !self.page.segments.is_empty() {
            self.buffer_page();
        }
        self.write_pages(1)?;
        self.w.flush()?;
        Ok(self.w)
    }

    /// [`OggOpusWriter::finish`], first clamping the final granule position to pre-skip +
    /// `samples` (the input length at 48 kHz), so players drop the encoder's padding at the end
    /// even when every packet was given its full coded duration.
    pub fn finish_with_samples(mut self, samples: u64) -> Result<W> {
        let end = self.pre_skip + samples as i64;
        if self.page.granule > end {
            self.page.granule = end;
        } else if self.page.granule == -1
            && let Some(p) = self.pending.back_mut()
            && p.granule > end
        {
            p.granule = end;
        }
        self.finish()
    }

    fn to_us(t: i64) -> i64 {
        rescale_q(t, Rational::new(1, 48000), Rational::new(1, 1_000_000))
    }

    /// `ogg_buffer_page`.
    fn buffer_page(&mut self) {
        let page = std::mem::replace(&mut self.page, Page::new());
        self.start_granule = Some(page.granule);
        self.pending.push_back(page);
    }

    /// `ogg_buffer_data`: lace a packet into the current page, closing pages as they fill.
    fn buffer_data(&mut self, data: &[u8], granule: i64, header: bool) {
        let mut size = data.len();
        let total_segments = size / 255 + 1;
        let mut p = 0;
        // Avoid a continued page.
        if !header && !self.page.data.is_empty() && MAX_PAGE_SIZE - self.page.data.len() < size {
            self.buffer_page();
        }
        let mut i = 0;
        while i < total_segments {
            let segments = (total_segments - i).min(255 - self.page.segments.len());
            if i > 0 && self.page.segments.is_empty() {
                self.page.flags |= 1; // continued packet
            }
            self.page.segments.extend(std::iter::repeat_n(255u8, segments - 1));
            let len = size.min(segments * 255);
            self.page.segments.push((len - (segments - 1) * 255) as u8);
            self.page.data.extend_from_slice(&data[p..p + len]);
            p += len;
            size -= len;
            i += segments;
            if i == total_segments {
                self.page.granule = granule;
            }
            if self.page.segments.len() == 255 {
                self.buffer_page();
            } else if !header && self.pref_duration > 0 {
                let start = Self::to_us(self.start_granule.unwrap_or(0));
                let next = Self::to_us(self.page.granule);
                if next - start >= self.pref_duration {
                    self.buffer_page();
                }
            }
        }
    }

    /// `ogg_write_pages`: flush 0 keeps the last page back, 1 writes all and marks the last one
    /// end-of-stream, 2 writes all.
    fn write_pages(&mut self, flush: u8) -> Result<()> {
        while !self.pending.is_empty() {
            if self.pending.len() < 2 && flush == 0 {
                break;
            }
            let eos = flush == 1 && self.pending.len() == 1;
            let page = self.pending.pop_front().unwrap();
            self.write_page(&page, if eos { 4 } else { 0 })?;
        }
        Ok(())
    }

    /// `ogg_write_page`.
    fn write_page(&mut self, page: &Page, extra_flags: u8) -> Result<()> {
        let mut h = Vec::with_capacity(27 + page.segments.len());
        h.extend_from_slice(b"OggS");
        h.push(0);
        h.push(page.flags | extra_flags);
        h.extend_from_slice(&page.granule.to_le_bytes());
        h.extend_from_slice(&self.serial.to_le_bytes());
        h.extend_from_slice(&self.page_counter.to_le_bytes());
        self.page_counter = self.page_counter.wrapping_add(1);
        h.extend_from_slice(&[0; 4]);
        h.push(page.segments.len() as u8);
        h.extend_from_slice(&page.segments);
        let crc = ogg_crc(ogg_crc(0, &h), &page.data);
        h[22..26].copy_from_slice(&crc.to_le_bytes());
        self.w.write_all(&h)?;
        self.w.write_all(&page.data)?;
        Ok(())
    }
}

/// The OpusTags packet: "OpusTags", then a Vorbis comment block (`ff_vorbiscomment_write`).
fn opus_tags(vendor: &str, comments: &[(String, String)]) -> Vec<u8> {
    let mut t = Vec::with_capacity(64);
    t.extend_from_slice(b"OpusTags");
    t.extend_from_slice(&(vendor.len() as u32).to_le_bytes());
    t.extend_from_slice(vendor.as_bytes());
    t.extend_from_slice(&(comments.len() as u32).to_le_bytes());
    for (k, v) in comments {
        t.extend_from_slice(&((k.len() + 1 + v.len()) as u32).to_le_bytes());
        t.extend_from_slice(k.as_bytes());
        t.push(b'=');
        t.extend_from_slice(v.as_bytes());
    }
    t
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mux::wav::test_ffmpeg as tf;

    struct RefPage {
        flags: u8,
        granule: i64,
        serial: u32,
        seq: u32,
        segments: Vec<u8>,
    }

    /// A tiny Ogg reader: pages, and packets with the granule of the page they end on.
    fn read_ogg(b: &[u8]) -> (Vec<RefPage>, Vec<(Vec<u8>, i64)>) {
        let mut pages = Vec::new();
        let mut packets = Vec::new();
        let mut cur = Vec::new();
        let mut i = 0;
        while i < b.len() {
            assert_eq!(&b[i..i + 4], b"OggS", "page at {i}");
            let nseg = b[i + 26] as usize;
            let segments = b[i + 27..i + 27 + nseg].to_vec();
            let mut hdr = b[i..i + 27 + nseg].to_vec();
            let crc = u32::from_le_bytes(hdr[22..26].try_into().unwrap());
            hdr[22..26].fill(0);
            let len: usize = segments.iter().map(|&s| s as usize).sum();
            let data = &b[i + 27 + nseg..i + 27 + nseg + len];
            assert_eq!(ogg_crc(ogg_crc(0, &hdr), data), crc, "page CRC at {i}");
            let granule = i64::from_le_bytes(b[i + 6..i + 14].try_into().unwrap());
            let mut off = 0;
            for &s in &segments {
                cur.extend_from_slice(&data[off..off + s as usize]);
                off += s as usize;
                if s < 255 {
                    packets.push((std::mem::take(&mut cur), granule));
                }
            }
            pages.push(RefPage {
                flags: b[i + 5],
                granule,
                serial: u32::from_le_bytes(b[i + 14..i + 18].try_into().unwrap()),
                seq: u32::from_le_bytes(b[i + 18..i + 22].try_into().unwrap()),
                segments,
            });
            i += 27 + nseg + len;
        }
        (pages, packets)
    }

    #[test]
    fn ogg_crc_known_value() {
        // The CRC of an Ogg page is the polynomial 0x04C11DB7 with no reflection: "123456789"
        // gives CRC-32/MPEG-2's value without its initial 0xFFFFFFFF, i.e. 0x89A1897F.
        assert_eq!(ogg_crc(0, b"123456789"), 0x89A1_897F);
    }

    #[test]
    fn ogg_packet_durations() {
        assert_eq!(opus_packet_samples(&[0xFC]), Some(960)); // CELT 20 ms, one frame
        assert_eq!(opus_packet_samples(&[0xFD]), Some(1920)); // two frames
        assert_eq!(opus_packet_samples(&[0x03, 0x03]), Some(1440)); // SILK 10 ms x3
        assert_eq!(opus_packet_samples(&[0x1B, 0x03]), None); // 3 x 60 ms: over 120 ms
        assert_eq!(opus_packet_samples(&[]), None);
    }

    /// Re-muxes ffmpeg's libopus output and compares the files and the decoded sound.
    fn remux_case(ff: &std::path::Path, dir: &std::path::Path, name: &str, source: &str, extra: &[&str]) {
        let refp = dir.join(format!("{name}.opus"));
        let mut args: Vec<&str> = vec!["-f", "lavfi", "-i", source];
        args.extend_from_slice(extra);
        let ref_s = refp.to_string_lossy().into_owned();
        args.extend_from_slice(&["-c:a", "libopus", "-b:a", "128k", "-fflags", "+bitexact", "-flags:a", "+bitexact", "-f", "opus", &ref_s]);
        tf::run(ff, &args);
        let want = std::fs::read(&refp).unwrap();
        let (ref_pages, ref_packets) = read_ogg(&want);
        let head = &ref_packets[0].0;
        let tags = &ref_packets[1].0;
        assert_eq!(&tags[..8], b"OpusTags");
        // Parse the tags back into options.
        let vlen = u32::from_le_bytes(tags[8..12].try_into().unwrap()) as usize;
        let vendor = String::from_utf8(tags[12..12 + vlen].to_vec()).unwrap();
        let mut o = 12 + vlen;
        let n = u32::from_le_bytes(tags[o..o + 4].try_into().unwrap());
        o += 4;
        let mut comments = Vec::new();
        for _ in 0..n {
            let l = u32::from_le_bytes(tags[o..o + 4].try_into().unwrap()) as usize;
            let kv = std::str::from_utf8(&tags[o + 4..o + 4 + l]).unwrap();
            let (k, v) = kv.split_once('=').unwrap();
            comments.push((k.to_string(), v.to_string()));
            o += 4 + l;
        }
        let opts = OggOpusOptions { vendor, comments, ..Default::default() };
        let mut w = OggOpusWriter::with_options(Vec::new(), head, opts.clone()).unwrap();
        let audio = &ref_packets[2..];
        let final_granule = audio.last().unwrap().1;
        let mut sum = 0i64;
        for (k, (p, _)) in audio.iter().enumerate() {
            let d = if k + 1 == audio.len() { (final_granule - sum) as u32 } else { opus_packet_samples(p).unwrap() };
            sum += d as i64;
            w.write_packet(p, d).unwrap();
        }
        let got = w.finish().unwrap();
        let (our_pages, _) = read_ogg(&got);
        assert_eq!(our_pages.len(), ref_pages.len(), "{name}: page count");
        for (k, (a, b)) in our_pages.iter().zip(&ref_pages).enumerate() {
            assert_eq!((a.flags, a.granule, a.serial, a.seq, &a.segments), (b.flags, b.granule, b.serial, b.seq, &b.segments), "{name}: page {k}");
        }
        assert!(got == want, "{name}: bytes differ from ffmpeg's");

        // The same, with full-length packets and the length given at the end.
        let mut w = OggOpusWriter::with_options(Vec::new(), head, opts).unwrap();
        for (p, _) in audio {
            w.write_packet(p, opus_packet_samples(p).unwrap()).unwrap();
        }
        let pre = w.pre_skip() as i64;
        let got2 = w.finish_with_samples((final_granule - pre) as u64).unwrap();
        assert_eq!(read_ogg(&got2).0.last().unwrap().granule, final_granule, "{name}: end trimming");

        // ffmpeg decodes ours to exactly its own file's samples, with no complaints.
        let ours = dir.join(format!("{name}-ours.opus"));
        std::fs::write(&ours, &got).unwrap();
        let ours2 = dir.join(format!("{name}-ours2.opus"));
        std::fs::write(&ours2, &got2).unwrap();
        let a = tf::decode(ff, &refp, "f32le");
        assert!(!a.is_empty());
        assert!(tf::decode(ff, &ours, "f32le") == a, "{name}: decoded samples differ");
        assert!(tf::decode(ff, &ours2, "f32le") == a, "{name}: decoded samples differ (finish_with_samples)");
        let err = tf::run(ff, &["-i", &ours.to_string_lossy(), "-f", "null", "-"]);
        assert!(err.trim().is_empty(), "{name}: ffmpeg -f null printed {err}");
        // And with our own strings, ffmpeg still reads it cleanly.
        let mut w = OggOpusWriter::new(Vec::new(), head).unwrap();
        let mut sum = 0i64;
        for (k, (p, _)) in audio.iter().enumerate() {
            let d = if k + 1 == audio.len() { (final_granule - sum) as u32 } else { opus_packet_samples(p).unwrap() };
            sum += d as i64;
            w.write_packet(p, d).unwrap();
        }
        let ours3 = dir.join(format!("{name}-ours3.opus"));
        std::fs::write(&ours3, w.finish().unwrap()).unwrap();
        assert!(tf::decode(ff, &ours3, "f32le") == a, "{name}: decoded samples differ (Captare tags)");
    }

    #[test]
    fn ogg_opus_matches_ffmpeg() {
        let Some(ff) = tf::ffmpeg() else { return };
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        remux_case(&ff, d, "sine", "sine=f=440:d=3.3", &["-ac", "2"]);
        remux_case(&ff, d, "noise", "anoisesrc=d=2.71:c=pink:r=48000:a=0.5", &["-ac", "2"]);
        remux_case(&ff, d, "mono44k", "sine=f=1000:d=1.234:sample_rate=44100", &["-ar", "24000"]);
        // Long enough for several 1-second pages, and big packets.
        remux_case(&ff, d, "long", "anoisesrc=d=7.5:c=white:r=48000", &["-ac", "2"]);
    }
}
