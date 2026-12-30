//! The Vorbis or Opus sound of Ogg files, packet by packet, alone or beside other streams, and of
//! several such files one after the other (a "chained" file). Windows gives their sound a wrong
//! time after a seek (half a second off and more), plays Opus' encoder padding and stops at the
//! first of several.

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

/// How far into a file its sound's headers may reach.
const HEADERS: u64 = 64 << 20;

/// The next page from here that starts before `end`.
fn page(f: &mut BufReader<File>, end: u64) -> Result<Option<Page>> {
    let mut at = f.stream_position()?;
    let mut h = [0u8; 27];
    loop {
        if at >= end {
            return Ok(None);
        }
        let here = f.stream_position()?;
        f.seek_relative(at as i64 - here as i64)?;
        if f.read_exact(&mut h).is_err() {
            return Ok(None);
        }
        if !h.starts_with(b"OggS\0") {
            // After damage, or looked for from the middle of one.
            at += h[1..].iter().position(|b| *b == b'O').map_or(27, |i| i as u64 + 1);
            continue;
        }
        let mut lacing = vec![0; h[26] as usize];
        let mut data = Vec::new();
        if f.read_exact(&mut lacing).is_err() {
            // (Four bytes that only look like a page, at the end.)
            at += 4;
            continue;
        }
        let size = lacing.iter().map(|n| *n as u64).sum();
        f.take(size).read_to_end(&mut data)?;
        let said = u32::from_le_bytes(h[22..26].try_into()?);
        h[22..26].fill(0);
        if data.len() as u64 == size && [&h[..], &lacing, &data].iter().fold(0, |c, b| crate::mux::ogg::ogg_crc(c, b)) != said {
            at += 4;
            continue;
        }
        let granule = u64::from_le_bytes(h[6..14].try_into()?);
        return Ok(Some(Page { at, goes_on: h[5] & 1 != 0, first: h[5] & 2 != 0, last: h[5] & 4 != 0, granule: (granule != u64::MAX).then_some(granule), serial: u32::from_le_bytes(h[14..18].try_into()?), lacing, data }));
    }
}

/// The next page of the stream `serial` that starts before `end`.
fn page_of(f: &mut BufReader<File>, end: u64, serial: u32) -> Result<Option<Page>> {
    while let Some(p) = page(f, end)? {
        if p.serial == serial {
            return Ok(Some(p));
        }
    }
    Ok(None)
}

/// The sound of one of the files in a file.
struct Link {
    serial: u32,
    /// Vorbis' packets; Opus' say themselves how long they are.
    sizes: Option<Sizes>,
    rate: u32,
    /// Its headers, as Matroska keeps them, and the samples at the start that are not played.
    headers: Vec<u8>,
    lead: u32,
    /// Where its sound begins in the file, and where the next one does.
    start: u64,
    stop: u64,
    /// The sample its first page starts at, when that is after 0 (cut out of a longer one).
    begin: i64,
    /// How many samples are played, and from which second on.
    samples: u64,
    from: f64,
}

/// The sound and its state while it is read.
pub(super) struct Ogg {
    links: Vec<Link>,
    /// Which one is being read.
    now: usize,
    /// What a packet has so far.
    part: Vec<u8>,
    /// Whether `part` is the beginning of one, not the end of one that began before a seek.
    whole: bool,
    /// The sample the next packet starts at, once known.
    next: Option<i64>,
    /// Whether there is nothing but this sound.
    pub alone: bool,
}

/// Whether a stream's first packet is sound FFmpeg knows, and whether it is read here.
fn sound(head: &[u8]) -> Option<bool> {
    let ours = head.starts_with(b"\x01vorbis") || cfg!(feature = "worker") && head.starts_with(b"OpusHead");
    (ours || [&b"OpusHead"[..], b"\x7FFLAC", b"fLaC", b"Speex   "].iter().any(|m| head.starts_with(m))).then_some(ours)
}

/// The codec of an Ogg file's pictures, by FFmpeg's name for it.
#[cfg(feature = "platform")]
pub fn video_codec(path: &std::path::Path) -> Option<&'static str> {
    let mut f = BufReader::new(File::open(path).ok()?);
    let mut end = 1;
    while let Some(p) = page(&mut f, end).ok()?.filter(|p| p.first) {
        for (mark, name) in [(&b"\x80theora"[..], "theora"), (b"OVP80", "vp8"), (b"BBCD\0", "dirac")] {
            if p.data.starts_with(mark) {
                return Some(name);
            }
        }
        end = u64::MAX;
    }
    None
}

impl Ogg {
    /// `None` for files whose (first) sound is another.
    pub fn open(f: &mut BufReader<File>, len: u64) -> Result<Option<Ogg>> {
        f.seek(SeekFrom::Start(0))?;
        let mut serials = Vec::new();
        let Some((first, mut alone)) = Ogg::link(f, 0, len, &mut serials)? else { return Ok(None) };
        let mut o = Ogg { links: vec![first], now: 0, part: Vec::new(), whole: true, next: None, alone: true };
        if o.more_follow(f, len, &serials)? {
            let mut at = o.links[0].start;
            f.seek(SeekFrom::Start(at))?;
            while let Some(p) = page(f, len)? {
                if !p.first {
                    continue;
                }
                at = p.at;
                let before = o.links.last_mut().unwrap();
                f.seek(SeekFrom::Start(at))?;
                match Ogg::link(f, at, len, &mut serials)? {
                    Some((l, only)) => {
                        before.stop = at;
                        alone &= only;
                        f.seek(SeekFrom::Start(l.start))?;
                        o.links.push(l);
                    }
                    // Something else, or damaged: past its first pages.
                    None => {
                        before.stop = before.stop.min(at);
                        f.seek(SeekFrom::Start(at))?;
                        while page(f, len)?.is_some_and(|p| p.first) {}
                    }
                }
            }
        }
        o.alone = alone;
        let mut from = 0.0;
        for i in 0..o.links.len() {
            o.measure(f, i)?;
            o.links[i].from = from;
            from += o.links[i].samples as f64 / o.links[i].rate as f64;
        }
        o.links.retain(|l| l.samples > 0);
        (o.now, o.next) = (0, None);
        Ok((!o.links.is_empty()).then_some(o))
    }

    /// What begins here: its sound, and whether there is nothing else.
    fn link(f: &mut BufReader<File>, at: u64, len: u64, serials: &mut Vec<u32>) -> Result<Option<(Link, bool)>> {
        // Every stream has a page with its first packet, before anything else.
        let mut found = None;
        let (mut streams, mut held) = (0, None);
        while let Some(p) = page(f, if streams == 0 { at + 1 } else { len })? {
            if !p.first {
                held = Some(p);
                break;
            }
            streams += 1;
            serials.push(p.serial);
            if found.is_none() && let Some(ours) = sound(&p.data) {
                found = Some((ours, p.serial, p.data));
            }
        }
        let Some((true, serial, head)) = found else { return Ok(None) };
        let (mut packets, mut part) = (vec![head], Vec::new());
        let opus = packets[0].starts_with(b"OpusHead");
        let heads = if opus { 2 } else { 3 };
        while packets.len() < heads {
            let next = match held.take() {
                Some(p) => Some(p),
                None => page(f, len.min(at + HEADERS))?,
            };
            let Some(p) = next.filter(|p| !p.first) else { return Ok(None) };
            if p.serial != serial {
                continue;
            }
            let mut i = 0;
            for n in &p.lacing {
                part.extend_from_slice(p.data.get(i..i + *n as usize).unwrap_or_default());
                i += *n as usize;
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
        Ok(Some((Link { serial, sizes, rate, headers, lead, start, stop: len, begin: 0, samples: 0, from: 0.0 }, streams == 1)))
    }

    /// Whether other files follow the first, whose streams are `serials`: without reading all of
    /// it, from its end and some places in between.
    fn more_follow(&self, f: &mut BufReader<File>, len: u64, serials: &[u32]) -> Result<bool> {
        let l = &self.links[0];
        let mut reached = 0;
        for i in 1..=16 {
            let at = if i == 16 { len.saturating_sub(2 * PAGE as u64) } else { l.start + (len - l.start) / 16 * i };
            f.seek(SeekFrom::Start(at.max(l.start)))?;
            // (The last pages may be another stream's.)
            for _ in 0..if i == 16 { u32::MAX } else { 8 } {
                let Some(p) = page(f, len)? else { break };
                if p.first || !serials.contains(&p.serial) {
                    return Ok(true);
                }
                // The same file twice: it begins again.
                if p.serial == l.serial && let Some(g) = p.granule {
                    if g < reached {
                        return Ok(true);
                    }
                    reached = g;
                }
            }
        }
        Ok(false)
    }

    /// Finds where a link's sound begins and ends.
    fn measure(&mut self, f: &mut BufReader<File>, i: usize) -> Result<()> {
        let (start, stop, serial) = (self.links[i].start, self.links[i].stop, self.links[i].serial);
        f.seek(SeekFrom::Start(start))?;
        self.reset();
        (self.now, self.whole) = (i, true);
        while let Some(all) = self.pieces(f, stop)? {
            // (Vorbis' first packet only starts the decoder.)
            let first = if self.links[i].sizes.is_some() { all.get(1).map(|p| p.1).or(self.next) } else { all.first().map(|p| p.1) };
            if !all.is_empty() {
                self.links[i].begin = first.unwrap_or(0).max(0);
                break;
            }
        }
        let (mut to, mut back) = (stop, 2 * PAGE as u64);
        let end = loop {
            let from = start.max(stop.saturating_sub(back));
            f.seek(SeekFrom::Start(from))?;
            let mut end = None;
            while let Some(p) = page_of(f, to, serial)? {
                end = p.granule.or(end);
            }
            if end.is_some() || from == start {
                break end;
            }
            // (A page may begin before here.)
            to = from + PAGE as u64;
            back *= 4;
        };
        let l = &mut self.links[i];
        l.samples = end.map_or(0, |e| (e as i64).saturating_sub(l.lead as i64).saturating_sub(l.begin).max(0) as u64);
        self.reset();
        self.whole = true;
        Ok(())
    }

    /// After a seek.
    pub fn reset(&mut self) {
        self.part.clear();
        (self.whole, self.next) = (false, None);
        self.links.iter_mut().filter_map(|l| l.sizes.as_mut()).for_each(Sizes::reset);
    }

    /// Which of the files in the file the packets last read are from, and from which second on it
    /// is played.
    pub fn link_now(&self) -> (usize, f64) {
        (self.now, self.links[self.now].from)
    }

    /// Its headers, as Matroska keeps them.
    pub fn headers(&self) -> &[u8] {
        &self.links[self.now].headers
    }

    /// Its samples that are played, and how many there are in a second.
    pub fn samples(&self) -> (u64, u32) {
        (self.links[self.now].samples, self.links[self.now].rate)
    }

    /// Where the first sound is in the file, and the second it starts at.
    pub fn start(&self) -> (u64, f64) {
        (self.links[0].start, -(self.links[0].lead as f64) / self.links[0].rate as f64)
    }

    /// Seconds.
    pub fn duration(&self) -> f64 {
        self.links.iter().map(|l| l.samples as f64 / l.rate as f64).sum()
    }

    /// The packets that end in the next page and the seconds they start at; `None` at the end.
    #[allow(clippy::type_complexity)]
    pub fn read(&mut self, f: &mut BufReader<File>) -> Result<Option<Vec<(Vec<u8>, f64)>>> {
        let at = f.stream_position()?;
        // (Behind a seek, or between two.)
        let here = self.links.iter().rposition(|l| l.start <= at).unwrap_or(0);
        if here != self.now {
            self.reset();
            self.now = here;
        }
        self.whole |= at == self.links[here].start;
        loop {
            let stop = self.links[self.now].stop;
            if let Some(all) = self.pieces(f, stop)? {
                let l = &self.links[self.now];
                return Ok(Some(all.into_iter().map(|(b, s)| (b, l.from + (s - l.begin) as f64 / l.rate as f64)).collect()));
            }
            let Some(next) = self.links.get(self.now + 1) else { return Ok(None) };
            f.seek(SeekFrom::Start(next.start))?;
            self.reset();
            (self.now, self.whole) = (self.now + 1, true);
        }
    }

    /// The packets that end in the next page before `end`, and the samples they start at.
    #[allow(clippy::type_complexity)]
    fn pieces(&mut self, f: &mut BufReader<File>, end: u64) -> Result<Option<Vec<(Vec<u8>, i64)>>> {
        let l = &mut self.links[self.now];
        let Some(p) = page_of(f, end, l.serial)? else { return Ok(None) };
        let begins = self.whole && self.next.is_none();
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
                    let samples = match &mut l.sizes {
                        Some(s) => s.packet(&packet),
                        None => crate::mux::ogg::opus_packet_samples(&packet).unwrap_or(0),
                    } as i64;
                    out.push((packet, sum));
                    sum += samples;
                }
            }
        }
        // The last page may end before its packets do; any other says where they do.
        let by_page = p.granule.map(|g| (g as i64).saturating_sub(l.lead as i64).saturating_sub(sum));
        let from = match self.next {
            Some(n) if p.last => n,
            None if p.last && begins => -(if l.sizes.is_some() { out.get(1).map_or(sum, |o| o.1) } else { l.lead as i64 }),
            n => by_page.or(n).unwrap_or(0),
        };
        if !out.is_empty() {
            self.next = Some(from + sum);
        }
        out.iter_mut().for_each(|o| o.1 += from);
        Ok(Some(out))
    }

    /// To the last page whose packets all end before `secs`.
    pub fn seek(&mut self, f: &mut BufReader<File>, secs: f64) -> Result<()> {
        self.reset();
        self.now = self.links.iter().rposition(|l| l.from <= secs).unwrap_or(0);
        let l = &self.links[self.now];
        let sample = (((secs - l.from).max(0.0) * l.rate as f64) as u64).saturating_add(l.lead as u64).saturating_add(l.begin as u64);
        let (mut lo, mut hi) = (l.start, l.stop);
        while hi - lo > PAGE as u64 {
            let mid = lo + (hi - lo) / 2;
            f.seek(SeekFrom::Start(mid))?;
            // (A packet longer than a page has pages without a time.)
            let found = loop {
                match page_of(f, hi, l.serial)? {
                    Some(p) if p.granule.is_none() => {}
                    p => break p,
                }
            };
            match found {
                Some(p) if p.granule.is_some_and(|g| g <= sample) => lo = p.at,
                _ => hi = mid,
            }
        }
        f.seek(SeekFrom::Start(lo))?;
        let mut at = lo;
        while let Some(p) = page_of(f, l.stop, l.serial)?.filter(|p| p.granule.is_none_or(|g| g <= sample)) {
            at = p.at;
        }
        f.seek(SeekFrom::Start(at))?;
        self.whole = at == l.start;
        Ok(())
    }
}

#[cfg(all(test, any(windows, target_os = "linux"), feature = "worker"))]
mod tests {
    use std::path::Path;

    use crate::filter::reftool::ffmpeg;
    use crate::stream_sound::StreamSound;

    /// All blocks with their times, from `from` on.
    #[allow(clippy::type_complexity)]
    fn blocks(f: &str, from: Option<f64>) -> (StreamSound, Vec<(Vec<f32>, f64, (u32, u16))>) {
        let mut s = StreamSound::open(Path::new(f)).unwrap().unwrap_or_else(|| panic!("{f}: not read here"));
        if let Some(t) = from {
            s.seek(t).unwrap();
        }
        let mut all = Vec::new();
        while let Some((b, t)) = s.next().unwrap() {
            all.push((b, t, (s.info.sample_rate, s.info.channels)));
        }
        (s, all)
    }

    fn floats(b: &[u8]) -> Vec<f32> {
        b.as_chunks::<4>().0.iter().map(|c| f32::from_le_bytes(*c)).collect()
    }

    fn same(a: &[f32], b: &[f32]) -> bool {
        a.len() == b.len() && a.iter().zip(b).all(|(a, b)| a + 0.0 == b + 0.0)
    }

    /// Vorbis beside pictures in Ogg, and in AVI: FFmpeg's samples, at the source's times, from
    /// the start and after a seek.
    #[test]
    fn vorbis_beside_pictures_is_ffmpegs() {
        let Some(ff) = ffmpeg() else { return };
        let source = ff.path("source.ogg");
        ff.run(&["-v", "error", "-f", "lavfi", "-i", "aevalsrc='0.4*sin(900*t*(1+t))|0.3*sin(2000*t)':s=44100:d=20", "-c:a", "libvorbis", &source]);
        let files: [(&str, &[&str]); 6] = [
            ("theora.ogv", &["-c:v", "libtheora", "-b:v", "600k"]),
            ("vp8.ogv", &["-c:v", "libvpx", "-deadline", "realtime", "-b:v", "600k", "-f", "ogg"]),
            ("mpeg4.avi", &["-c:v", "mpeg4"]),
            ("h264.avi", &["-c:v", "libx264", "-preset", "ultrafast"]),
            ("alone.avi", &["-vn"]),
            ("alone.ogg", &["-vn"]),
        ];
        for (name, video) in files {
            let f = ff.path(name);
            ff.run(&[&["-v", "error", "-f", "lavfi", "-i", "testsrc2=size=320x240:rate=25:duration=20", "-i", &source, "-map", "0", "-map", "1", "-pix_fmt", "yuv420p"][..], video, &["-c:a", "copy", &f]].concat());
            let want = floats(&ff.run(&["-v", "error", "-cpuflags", "0", "-i", &f, "-vn", "-f", "f32le", "-"]));
            let (s, all) = blocks(&f, None);
            let got: Vec<f32> = all.iter().flat_map(|b| b.0.iter().copied()).collect();
            eprintln!("{name}: {:?}, {} samples from {}, FFmpeg {}, {:?} s", s.info, got.len() / 2, all[0].1, want.len() / 2, s.duration);
            assert!(same(&got, &want), "{name}: other sound");
            assert_eq!(all[0].1, 0.0, "{name}");
            assert!(s.duration.is_none_or(|d| (d - 20.0).abs() < 0.03) && (s.duration.is_some() || name.ends_with(".avi") && name != "alone.avi"), "{name}: {:?}", s.duration);
            for at in [0.0, 7.7, 19.8, 3.3] {
                let (_, later) = blocks(&f, Some(at));
                let from = (later[0].1 * 44100.0).round() as usize;
                assert!(later[0].1 <= at && later[0].1 > at - 1.5, "{name}: at {} for {at}", later[0].1);
                let later: Vec<f32> = later.into_iter().flat_map(|b| b.0).collect();
                assert!(same(&later, &got[from * 2..]), "{name} from {at}: other sound");
            }
            // What is made of it.
            let out = ff.path("out.wav");
            crate::convert::convert(Path::new(&f), Path::new(&out), &crate::convert::Options::new(crate::convert::Preset::Wav), &mut |_| {}, &std::sync::atomic::AtomicBool::new(false)).unwrap();
            let n = ff.run(&["-v", "error", "-i", &out, "-f", "f32le", "-"]).len() / 8;
            assert!(n.abs_diff(want.len() / 2) <= 1, "{name}: {n} samples in the WAV");
        }
    }

    /// Files one after the other in one: each one's sound is what it is alone, without a gap and
    /// at its time, also when they differ in kind and after a seek. (FFmpeg decodes all with the
    /// first one's settings, which is noise when those differ, and stops where the rate or the
    /// number of channels changes.)
    #[test]
    fn joined_files_are_heard_to_the_end() {
        let Some(ff) = ffmpeg() else { return };
        let make = |name: &str, args: &[&str]| {
            let f = ff.path(name);
            ff.run(&[&["-v", "error", "-f", "lavfi", "-i", "aevalsrc='0.4*sin(900*t*(1+t))|0.3*sin(2000*t)':s=48000:d=3.3"][..], args, &[&f]].concat());
            let b = std::fs::read(&f).unwrap();
            let sound = floats(&ff.run(&["-v", "error", "-cpuflags", "0", "-i", &f, "-vn", "-f", "f32le", "-"]));
            (b, sound)
        };
        let vorbis = &["-c:a", "libvorbis"][..];
        let a = make("a.ogg", vorbis);
        let b = make("b.ogg", &[vorbis, &["-q:a", "8"]].concat());
        let mono = make("c.ogg", &[vorbis, &["-ac", "1"]].concat());
        let slow = make("d.ogg", &[vorbis, &["-ar", "22050"]].concat());
        let film = make("e.ogv", &[vorbis, &["-f", "lavfi", "-i", "testsrc2=size=160x96:rate=25:duration=3.3", "-map", "0", "-map", "1", "-c:v", "libtheora"]].concat());
        #[allow(unused_mut)]
        let mut cases = vec![("ab", vec![&a, &b]), ("aa", vec![&a, &a]), ("aba", vec![&a, &b, &a]), ("kinds", vec![&a, &mono, &slow, &b]), ("films", vec![&film, &film]), ("many", vec![&a; 40])];
        #[cfg(windows)]
        let opus = make("f.opus", &["-c:a", "libopus"]);
        #[cfg(windows)]
        cases.push(("opus", vec![&opus, &opus, &a]));
        for (name, parts) in cases {
            let f = ff.file(&format!("{name}.ogg"), &parts.iter().flat_map(|p| p.0.iter().copied()).collect::<Vec<u8>>());
            let (s, all) = blocks(&f, None);
            let got: Vec<f32> = all.iter().flat_map(|b| b.0.iter().copied()).collect();
            let want: Vec<f32> = parts.iter().flat_map(|p| p.1.iter().copied()).collect();
            eprintln!("{name}: {} samples for {}, {:?} s", got.len(), want.len(), s.duration);
            assert_eq!(got.len(), want.len(), "{name}");
            let worst = got.iter().zip(&want).map(|(a, b)| (a - b).abs()).fold(0.0, f32::max);
            assert!(worst < if name == "opus" { 1e-3 } else { 1e-30 }, "{name}: other sound, {worst}");
            let mut t = 0.0;
            for (b, at, (rate, channels)) in &all {
                assert!((at - t).abs() < 1e-6, "{name}: at {at}, not {t}");
                t += (b.len() / *channels as usize) as f64 / *rate as f64;
            }
            assert!((s.duration.unwrap() - t).abs() < 1e-6, "{name}");
            for to in [3.2, 3.5, t - 0.1, 1.0] {
                let (_, later) = blocks(&f, Some(to));
                let i = all.iter().position(|b| b.1 + 1e-6 >= later[0].1).unwrap();
                assert!(later[0].1 <= to && later[0].1 > to - 1.5, "{name}: at {} for {to}", later[0].1);
                assert!(later.len() == all.len() - i && later.iter().zip(&all[i..]).skip(1).all(|(a, b)| (a.1 - b.1).abs() < 1e-6 && a.2 == b.2 && (name == "opus" || same(&a.0, &b.0))), "{name} from {to}: other sound");
            }
        }
    }

    /// Damage to files of several recordings, with the pages' sums put right again as nothing
    /// behind them would be reached otherwise: no crash, and no end that never comes.
    #[test]
    fn anything_is_harmless() {
        let Some(ff) = ffmpeg() else { return };
        let make = |name: &str, args: &[&str]| {
            let f = ff.path(name);
            ff.run(&[&["-v", "error", "-f", "lavfi", "-i", "sine=sample_rate=48000:duration=1"][..], args, &[&f]].concat());
            std::fs::read(&f).unwrap()
        };
        let a = make("a.ogg", &["-c:a", "libvorbis"]);
        let b = make("b.ogg", &["-c:a", "libvorbis", "-ac", "1", "-ar", "22050"]);
        let film = make("c.ogv", &["-f", "lavfi", "-i", "testsrc2=size=64x48:rate=10:duration=1", "-map", "0", "-map", "1", "-c:a", "libvorbis", "-c:v", "libtheora"]);
        let opus = make("d.opus", &["-c:a", "libopus"]);
        let mut seed = 7u32;
        let mut rand = |n: usize| {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 8) as usize % n.max(1)
        };
        for (n, good) in [[&a[..], &b, &a].concat(), [&film[..], &a, &film].concat(), [&opus[..], &a, &opus].concat(), b.clone()].iter().enumerate() {
            let pages: Vec<usize> = good.windows(4).enumerate().filter(|w| w.1 == b"OggS").map(|w| w.0).chain([good.len()]).collect();
            for round in 0..250 {
                let mut all: Vec<Vec<u8>> = pages.windows(2).map(|w| good[w[0]..w[1]].to_vec()).collect();
                for _ in 0..1 + rand(6) {
                    let (i, j) = (rand(all.len()), rand(all.len()));
                    match rand(8) {
                        0 => drop(all.remove(i)),
                        1 => all.swap(i, j),
                        2 => {
                            let p = all[i].clone();
                            all.insert(j, p);
                        }
                        // The header: what the page is, its time, stream and number.
                        3 | 4 => {
                            let at = 4 + rand(24);
                            if let Some(x) = all[i].get_mut(at) {
                                *x = [0, 0xFF, 0x7F, rand(256) as u8][rand(4)];
                            }
                        }
                        5 => all[i].truncate(rand(400)),
                        _ => {
                            let at = rand(all[i].len());
                            if let Some(x) = all[i].get_mut(at) {
                                *x = rand(256) as u8;
                            }
                        }
                    }
                    if all.is_empty() {
                        break;
                    }
                }
                for p in all.iter_mut().filter(|p| p.len() >= 27) {
                    p[22..26].fill(0);
                    let crc = crate::mux::ogg::ogg_crc(0, p);
                    p[22..26].copy_from_slice(&crc.to_le_bytes());
                }
                let f = ff.file("bad.ogg", &all.concat());
                let t = std::time::Instant::now();
                if let Ok(Some(mut s)) = StreamSound::open(Path::new(&f)) {
                    let mut samples = 0;
                    while let Ok(Some((b, t))) = s.next() {
                        assert!(t.is_finite() && b.iter().all(|x| x.is_finite()), "{n} {round}");
                        samples += b.len();
                    }
                    assert!(samples < 48_000 * 2 * 60, "{n} {round}: {samples} samples");
                    for to in [1.4, 0.0, 99.0] {
                        let _ = s.seek(to);
                        let _ = s.next();
                    }
                }
                assert!(t.elapsed().as_secs() < 20, "{n} {round}: {:?}", t.elapsed());
            }
        }
    }
}
