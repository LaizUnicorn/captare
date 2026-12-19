//! One reader for every container captare-media reads itself (MP4/MOV/3GP and Matroska/WebM),
//! chosen by the file's first bytes, as FFmpeg's probing picks a demuxer.

use std::fs::File;
use std::io::{BufReader, Read};
use std::path::Path;

use anyhow::{Context, Result, bail};

use super::mkv::MkvReader;
use super::mp4::Mp4Reader;
#[cfg(feature = "platform")]
use crate::types::Rational;
use crate::types::{Packet, Track};

#[allow(clippy::large_enum_variant)] // one per open file
pub enum Demuxer {
    Mp4(Mp4Reader<BufReader<File>>),
    Mkv(MkvReader<BufReader<File>>),
}

/// What a file starts like.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Mp4,
    Matroska,
    Other,
}

/// Look at the first bytes of `path`.
pub fn sniff(path: &Path) -> Kind {
    let mut h = [0u8; 12];
    let Ok(mut f) = File::open(path) else { return Kind::Other };
    let n = f.read(&mut h).unwrap_or(0);
    if n >= 4 && h[..4] == [0x1A, 0x45, 0xDF, 0xA3] {
        return Kind::Matroska;
    }
    if n >= 8 && matches!(&h[4..8], b"ftyp" | b"moov" | b"mdat" | b"free" | b"skip" | b"wide" | b"pnot") {
        return Kind::Mp4;
    }
    Kind::Other
}

impl Demuxer {
    /// Open `path` when it is a container read here; `Ok(None)` for other files.
    pub fn open(path: &Path) -> Result<Option<Demuxer>> {
        Ok(match sniff(path) {
            Kind::Mp4 => Some(Demuxer::Mp4(Mp4Reader::open(path).with_context(|| format!("reading {}", path.display()))?)),
            Kind::Matroska => Some(Demuxer::Mkv(MkvReader::open(path).and_then(MkvReader::telling_mp2).with_context(|| format!("reading {}", path.display()))?)),
            Kind::Other => None,
        })
    }

    /// Open `path`, failing for containers not read here.
    pub fn open_known(path: &Path) -> Result<Demuxer> {
        match Demuxer::open(path)? {
            Some(d) => Ok(d),
            None => bail!("{} is not an MP4, MOV, MKV or WebM file", path.display()),
        }
    }

    pub fn tracks(&self) -> &[Track] {
        match self {
            Demuxer::Mp4(r) => r.tracks(),
            Demuxer::Mkv(r) => r.tracks(),
        }
    }

    /// Seconds, as FFmpeg reports the file's duration.
    pub fn duration(&self) -> Option<f64> {
        match self {
            Demuxer::Mp4(r) => r.duration(),
            Demuxer::Mkv(r) => r.duration_secs(),
        }
    }

    /// The next packet and the samples to drop from its end (audio only, else 0).
    #[allow(clippy::should_implement_trait)] // fallible: not an Iterator
    pub fn next(&mut self) -> Result<Option<(Packet, u32)>> {
        Ok(match self {
            Demuxer::Mp4(r) => r.next_packet_ext()?.map(|(p, x)| (p, x.discard_padding.unwrap_or(r.opus_discard()))),
            Demuxer::Mkv(r) => r.read_packet_with()?.map(|(p, x)| (p, x.discard_padding.max(0) as u32)),
        })
    }

    /// Of the packet last given: which part of the track it is in, from 0 (an edit list may have
    /// several: decoders begin anew with each), and whether FFmpeg decodes it without showing it.
    pub fn last_packet(&self) -> (u32, bool) {
        match self {
            Demuxer::Mp4(r) => r.last_packet(),
            Demuxer::Mkv(_) => (0, false),
        }
    }

    /// Where FFmpeg says the track starts, in its time base, when its demuxer knows before
    /// reading packets (MP4: not the pictures an edit list hides).
    pub fn start_time(&self, track: usize) -> Option<i64> {
        match self {
            Demuxer::Mp4(r) => r.start_time(track),
            Demuxer::Mkv(_) => None,
        }
    }

    /// How many parts a track's edit list plays.
    #[cfg(feature = "worker")]
    pub fn parts(&self, track: usize) -> usize {
        match self {
            Demuxer::Mp4(r) => r.edited(track).len().max(1),
            Demuxer::Mkv(_) => 1,
        }
    }

    /// The start of a track's stored sample (MP4 only).
    #[cfg(feature = "worker")]
    pub fn start_of(&mut self, track: usize, sample: usize) -> Option<Vec<u8>> {
        match self {
            Demuxer::Mp4(r) => r.start_of(track, sample),
            Demuxer::Mkv(_) => None,
        }
    }

    /// Where a track with several edits plays on from after a seek, see
    /// [`Mp4Reader::plays_on`].
    #[cfg(windows)]
    pub fn plays_on(&self, track: usize) -> Option<(usize, i64)> {
        match self {
            Demuxer::Mp4(r) => r.plays_on(track),
            Demuxer::Mkv(_) => None,
        }
    }

    /// The rate FFmpeg takes a track's pictures to be made in (MP4 only).
    #[cfg(feature = "platform")]
    pub fn guessed_rate(&self, track: usize) -> Option<Rational> {
        match self {
            Demuxer::Mp4(r) => r.guessed_rate(track),
            Demuxer::Mkv(_) => None,
        }
    }

    /// The pictures of a track in the order they are stored in (MP4 only: it has them in its
    /// header).
    #[cfg(feature = "platform")]
    pub fn stored_pictures(&self, track: usize) -> Option<Vec<super::shown::Stored>> {
        match self {
            Demuxer::Mp4(r) => {
                let mut all = r.stored_pictures(track);
                // FFmpeg parses VP8 and VP9 in full, and then a packet lasts one picture
                // (`compute_frame_duration`), however long the file says.
                if matches!(r.tracks().get(track)?.codec, crate::Codec::Vp8 | crate::Codec::Vp9) {
                    let (tb, rate) = (r.tracks()[track].time_base, r.made_rate(track)?);
                    let one = (rate.den as i128 * tb.den as i128 / (rate.num as i128 * tb.num as i128).max(1)) as i64;
                    all.iter_mut().for_each(|p| p.duration = one);
                }
                Some(all)
            }
            Demuxer::Mkv(_) => None,
        }
    }

    /// Whether this is Matroska / WebM (millisecond times).
    pub fn is_matroska(&self) -> bool {
        matches!(self, Demuxer::Mkv(_))
    }

    /// The samples a track's decoder output starts with that are not played, when the
    /// container says (Matroska CodecDelay); `None` for MP4, where the edit list puts them
    /// before time 0.
    pub fn start_padding(&self, track: usize) -> Option<u64> {
        match self {
            Demuxer::Mp4(_) => None,
            Demuxer::Mkv(r) => Some(r.track_info().get(track).map_or(0, |i| i.initial_padding.max(0) as u64)),
        }
    }

    /// See [`MkvReader::no_pictures`]; MP4 tracks are sought one by one anyway.
    pub fn no_pictures(&mut self) {
        if let Demuxer::Mkv(r) = self {
            r.no_pictures();
        }
    }

    /// To the first packet of every track.
    pub fn rewind(&mut self) -> Result<()> {
        match self {
            Demuxer::Mp4(r) => r.seek(0.0),
            Demuxer::Mkv(r) => r.rewind(),
        }
    }

    /// To the keyframes at or before `secs` (each track on its own).
    pub fn seek(&mut self, secs: f64) -> Result<()> {
        match self {
            Demuxer::Mp4(r) => r.seek(secs),
            Demuxer::Mkv(r) => r.seek(secs),
        }
    }

    /// [`Demuxer::seek`] to where the pictures of `track` can be shown from `secs` on. An MP4's
    /// keyframe is found by when it is decoded (as FFmpeg does), and may be shown after `secs`.
    pub fn seek_shown(&mut self, secs: f64, track: usize) -> Result<()> {
        self.seek(secs)?;
        let Some(tb) = self.tracks().get(track).map(|t| t.time_base) else { return Ok(()) };
        if self.is_matroska() {
            return Ok(());
        }
        let mut at = secs;
        while at > 0.0 {
            let first = loop {
                match self.next()? {
                    Some((p, _)) if p.track != track => {}
                    p => break p.map(|p| p.0.pts as f64 * tb.num as f64 / tb.den as f64),
                }
            };
            let late = first.map_or(0.0, |t| t - secs);
            if late > 1e-6 {
                at = (at - late.max(0.01)).max(0.0);
            }
            self.seek(at)?;
            if late <= 1e-6 {
                break;
            }
        }
        Ok(())
    }
}
