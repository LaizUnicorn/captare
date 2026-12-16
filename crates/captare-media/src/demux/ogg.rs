//! Ogg files of one Vorbis or Opus stream, packet by packet: Windows gives their sound a wrong
//! time after a seek (half a second off and more) and plays Opus' encoder padding.

use std::fs::File;
use std::io::{BufReader, Read, Seek, SeekFrom};

use anyhow::Result;

use crate::audio::vorbis::Sizes;

/// A page: where it starts, what it says and its data.
struct Page {
    at: u64,
    /// It goes on with the packet the one before ended in; the stream's first and last page.
    goes_on: bool,
    first: bool,
    last: bool,
    /// Samples up to the end of the last packet that ends in it.
    granule: Option<u64>,
    serial: u32,
    /// How long the pieces are: a packet ends with one under 255.
    lacing: Vec<u8>,
    data: Vec<u8>,
}

/// The largest page there is.
const PAGE: usize = 27 + 255 + 255 * 255;

/// The next page from here, at `end` at the latest.
fn page(f: &mut BufReader<File>, end: u64) -> Result<Option<Page>> {
    let mut at = f.stream_position()?;
    let mut h = [0u8; 27];
    loop {
        if at >= end {
            return Ok(None);
        }
        f.seek(SeekFrom::Start(at))?;
        if f.read_exact(&mut h).is_err() {
            return Ok(None);
        }
        if h.starts_with(b"OggS\0") {
            break;
        }
        // After damage, or looked for from the middle of one.
        at += h[1..].iter().position(|b| *b == b'O').map_or(27, |i| i as u64 + 1);
    }
    let mut lacing = vec![0; h[26] as usize];
    let mut data = Vec::new();
    if f.read_exact(&mut lacing).is_err() {
        return Ok(None);
    }
    f.take(lacing.iter().map(|n| *n as u64).sum()).read_to_end(&mut data)?;
    let granule = u64::from_le_bytes(h[6..14].try_into()?);
    Ok(Some(Page { at, goes_on: h[5] & 1 != 0, first: h[5] & 2 != 0, last: h[5] & 4 != 0, granule: (granule != u64::MAX).then_some(granule), serial: u32::from_le_bytes(h[14..18].try_into()?), lacing, data }))
}

/// The stream's state while it is read.
pub(super) struct Ogg {
    serial: u32,
    /// Vorbis' packets; Opus' say themselves how long they are.
    sizes: Option<Sizes>,
    /// What a packet has so far.
    part: Vec<u8>,
    /// Whether `part` is the beginning of one, not the end of one that began before a seek.
    whole: bool,
    /// The sample the next packet starts at, once known.
    next: Option<i64>,
    pub rate: u32,
    /// Its headers, as Matroska keeps them, and the samples at the start that are not played.
    pub headers: Vec<u8>,
    pub lead: u32,
    /// Where the sound begins in the file, and the sample its last page ends at.
    pub start: u64,
    pub end: u64,
}

impl Ogg {
    /// `None` for files with anything else in them.
    pub fn open(f: &mut BufReader<File>, len: u64) -> Result<Option<Ogg>> {
        f.seek(SeekFrom::Start(0))?;
        let Some(p) = page(f, 1)?.filter(|p| p.first && (p.data.starts_with(b"\x01vorbis") || cfg!(feature = "worker") && p.data.starts_with(b"OpusHead"))) else { return Ok(None) };
        let (serial, mut packets, mut part) = (p.serial, vec![p.data], Vec::new());
        let opus = packets[0].starts_with(b"OpusHead");
        let heads = if opus { 2 } else { 3 };
        while packets.len() < heads {
            let Some(p) = page(f, len)?.filter(|p| p.serial == serial && !p.first && f.stream_position().is_ok_and(|n| n < 64 << 20)) else { return Ok(None) };
            let mut at = 0;
            for n in &p.lacing {
                part.extend_from_slice(p.data.get(at..at + *n as usize).unwrap_or_default());
                at += *n as usize;
                if *n < 255 {
                    packets.push(std::mem::take(&mut part));
                }
            }
        }
        let start = f.stream_position()?;
        if packets.len() > heads || !part.is_empty() {
            return Ok(None);
        }
        let head = &packets[0];
        let (mut headers, mut rate, mut lead, mut sizes) = (head.clone(), 48000, 0, None);
        if opus {
            let (Some(1..), Some(skip)) = (head.get(9), head.get(10..12)) else { return Ok(None) };
            lead = u16::from_le_bytes(skip.try_into()?) as u32;
        } else {
            let (Some(1..), Some(r)) = (head.get(11), head.get(12..16)) else { return Ok(None) };
            rate = u32::from_le_bytes(r.try_into()?);
            headers = vec![2];
            for p in &packets[..2] {
                headers.extend(std::iter::repeat_n(255, p.len() / 255));
                headers.push((p.len() % 255) as u8);
            }
            headers.extend(packets.concat());
            sizes = crate::audio::vorbis::headers(&headers).and_then(Sizes::new).filter(|_| rate > 0);
            if sizes.is_none() {
                return Ok(None);
            }
        }
        // Another stream after this one is for the system.
        let mut end = None;
        f.seek(SeekFrom::Start(start.max(len.saturating_sub(2 * PAGE as u64))))?;
        while let Some(p) = page(f, len)? {
            if p.serial != serial {
                return Ok(None);
            }
            end = p.granule.or(end);
        }
        let Some(end) = end else { return Ok(None) };
        Ok(Some(Ogg { serial, sizes, part: Vec::new(), whole: true, next: None, rate, headers, lead, start, end: end.saturating_sub(lead as u64) }))
    }

    /// After a seek.
    pub fn reset(&mut self) {
        self.part.clear();
        (self.whole, self.next) = (false, None);
        if let Some(s) = &mut self.sizes {
            s.reset();
        }
    }

    /// The packets that end in the next page and the samples they start at; `None` at the end.
    #[allow(clippy::type_complexity)]
    pub fn read(&mut self, f: &mut BufReader<File>, len: u64) -> Result<Option<Vec<(Vec<u8>, i64)>>> {
        let Some(p) = page(f, len)? else { return Ok(None) };
        if p.serial != self.serial {
            return Ok(Some(Vec::new()));
        }
        if !p.goes_on {
            self.part.clear();
            self.whole = true;
        }
        let (mut out, mut at, mut sum) = (Vec::new(), 0, 0i64);
        for n in &p.lacing {
            self.part.extend_from_slice(p.data.get(at..at + *n as usize).unwrap_or_default());
            at += *n as usize;
            if *n < 255 {
                let packet = std::mem::take(&mut self.part);
                if std::mem::replace(&mut self.whole, true) {
                    let samples = match &mut self.sizes {
                        Some(s) => s.packet(&packet),
                        None => crate::mux::ogg::opus_packet_samples(&packet).unwrap_or(0),
                    } as i64;
                    out.push((packet, sum));
                    sum += samples;
                }
            }
        }
        // The last page may end before its packets do; any other says where they do.
        let by_page = p.granule.map(|g| g as i64 - self.lead as i64 - sum);
        let from = match self.next {
            Some(n) if p.last => n,
            n => by_page.or(n).unwrap_or(0),
        };
        if !out.is_empty() {
            self.next = Some(from + sum);
        }
        out.iter_mut().for_each(|o| o.1 += from);
        Ok(Some(out))
    }

    /// To the last page whose packets all end before `sample`.
    pub fn seek(&mut self, f: &mut BufReader<File>, len: u64, sample: u64) -> Result<()> {
        let sample = sample + self.lead as u64;
        let (mut lo, mut hi) = (self.start, len);
        while hi - lo > PAGE as u64 {
            let mid = lo + (hi - lo) / 2;
            f.seek(SeekFrom::Start(mid))?;
            match page(f, hi)? {
                Some(p) if p.serial == self.serial && p.granule.is_some_and(|g| g <= sample) => lo = p.at,
                _ => hi = mid,
            }
        }
        f.seek(SeekFrom::Start(lo))?;
        let mut at = lo;
        while let Some(p) = page(f, len)?.filter(|p| p.granule.is_none_or(|g| g <= sample)) {
            at = p.at;
        }
        f.seek(SeekFrom::Start(at))?;
        self.reset();
        Ok(())
    }
}
