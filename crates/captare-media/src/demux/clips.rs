//! Where one clip ends and the next begins in an MP4 or MOV joined without encoding again.
//!
//! HEVC's key frames need not start over: the pictures after one count on from those before
//! (an "open GOP", as x265 makes them). When such a key frame begins another clip, its count says
//! nothing about the clip before, and a decoder that goes on takes pictures of one clip for those
//! of the other: damaged, left out or in the wrong order. Here decoding starts anew there.
//! (FFmpeg goes on and loses pictures: "Duplicate POC in a sequence".)

use super::any::Demuxer;
use super::shown::Stored;
use crate::avc::rbsp;
use crate::colour::{Br, hevc_extradata_nals, hevc_poc_bits};
use crate::types::Codec;

/// What the slices' headers need from the parameter sets.
struct Sets {
    sps: [Option<(u32, bool)>; 16],
    /// SPS, output_flag_present_flag, num_extra_slice_header_bits.
    pps: Vec<Option<(usize, bool, u32)>>,
    size: usize,
}

/// A picture's place in its sequence, as its first slice has it.
struct Place {
    poc: i64,
    /// The count goes round after this many.
    round: i64,
    /// CRA: a key frame that may count on.
    open: bool,
}

impl Sets {
    fn new(extradata: &[u8]) -> Sets {
        let (nals, size) = hevc_extradata_nals(extradata);
        let mut s = Sets { sps: [None; 16], pps: vec![None; 64], size };
        nals.iter().for_each(|n| s.take(n));
        s
    }

    fn take(&mut self, nal: &[u8]) {
        match nal.first().map(|b| b >> 1 & 0x3F) {
            Some(33) => {
                if let Some((id, bits, planes)) = hevc_poc_bits(nal) {
                    self.sps[id as usize & 15] = Some((bits, planes));
                }
            }
            Some(34) => {
                let r = rbsp(nal);
                let mut g = Br::new(r.get(2..).unwrap_or(&[]));
                if let (Some(p @ 0..64), Some(s @ 0..16)) = (g.ue(), g.ue()) {
                    g.bit(); // dependent_slice_segments_enabled_flag
                    let output = g.flag();
                    self.pps[p as usize] = Some((s as usize, output, g.bits(3)));
                }
            }
            _ => {}
        }
    }

    fn place(&mut self, packet: &[u8]) -> Option<Place> {
        for nal in units(packet, self.size) {
            let kind = nal.first()? >> 1 & 0x3F;
            if kind >= 32 {
                self.take(nal);
                continue;
            }
            let r = rbsp(nal.get(..64).unwrap_or(nal));
            let mut g = Br::new(r.get(2..)?);
            if !g.flag() {
                return None; // not the first slice
            }
            if (16..=23).contains(&kind) {
                g.bit(); // no_output_of_prior_pics_flag
            }
            let (sps, output, extra) = (*self.pps.get(g.ue()? as usize)?)?;
            let (bits, planes) = self.sps[sps]?;
            if matches!(kind, 19 | 20) {
                return Some(Place { poc: 0, round: 1 << bits, open: false });
            }
            g.bits(extra);
            g.ue()?; // slice_type
            if output {
                g.bit();
            }
            if planes {
                g.bits(2);
            }
            return Some(Place { poc: g.bits(bits) as i64, round: 1 << bits, open: kind == 21 });
        }
        None
    }
}

/// The packet's units, each after its length in `size` bytes; of the one `packet` ends in, what
/// there is.
fn units(packet: &[u8], size: usize) -> Vec<&[u8]> {
    let (mut all, mut rest) = (Vec::new(), packet);
    while let Some((len, data)) = rest.split_at_checked(size).filter(|(_, d)| !d.is_empty()) {
        let len = len.iter().fold(0, |n, b| n << 8 | *b as usize).min(data.len());
        all.push(&data[..len]);
        rest = &data[len..];
    }
    all
}

/// The decoding times of the key frames that begin another clip.
pub fn begins(d: &mut Demuxer, track: usize) -> Vec<i64> {
    find(d, track).unwrap_or_default()
}

fn find(d: &mut Demuxer, track: usize) -> Option<Vec<i64>> {
    let t = d.tracks().get(track)?;
    // (The parts of an edit list are known, and start anew already.)
    if t.codec != Codec::Hevc || d.parts(track) > 1 {
        return None;
    }
    let mut sets = Sets::new(&t.extradata);
    let all = d.stored_pictures(track)?;
    let keys: Vec<usize> = (0..all.len()).filter(|i| all[*i].keyframe).collect();
    // (Every picture a key frame: nothing counts on.)
    if keys.len() < 2 || keys.len() == all.len() {
        return None;
    }
    // How long a picture lasts: on average, as a rate in a coarse time base gives them of
    // different lengths (1/60 s in 1/16000: 256 and 272).
    let one = |a: &[Stored]| match (a.first(), a.last()) {
        (Some(f), Some(l)) if a.len() > 1 && l.dts > f.dts => (l.dts - f.dts) as f64 / (a.len() - 1) as f64,
        _ => a.first().map_or(1, |s| s.duration.max(1)) as f64,
    };
    let duration = one(&all);
    let mut begins = Vec::new();
    let mut before: Option<(usize, Place)> = None;
    for (n, &k) in keys.iter().enumerate() {
        let now = d.start_of(track, k).and_then(|p| sets.place(&p));
        if let (Some((b, was)), Some(now)) = (&before, &now)
            && now.open
        {
            let to = keys.get(n + 1).copied().unwrap_or(all.len());
            let step = (now.poc - was.poc).rem_euclid(now.round);
            // Leading pictures as their units say (RADL, RASL: they come right after the key
            // frame), or else by their times. (Times copied through Matroska's milliseconds can
            // put a key frame's own before those of the pictures leading it.)
            let mut leading = |from: usize, to: usize| {
                let said = (from + 1..to).map(|i| d.start_of(track, i).and_then(|p| first_kind(&p, sets.size))).take_while(|k| k.is_some_and(|k| (6..=9).contains(&k)));
                let said = said.count();
                let by_kind = d.start_of(track, from + 1 + said).and_then(|p| first_kind(&p, sets.size)).is_some() || from + 1 + said >= to;
                if by_kind { said as i64 } else { all[from..to].iter().filter(|s| s.pts < all[from].pts).count() as i64 }
            };
            let by_count = (k - b) as i64 - leading(*b, k) + leading(k, to);
            let by_time = ((all[k].pts - all[*b].pts) as f64 / duration).round() as i64;
            if step != by_count.rem_euclid(now.round) && step != by_time.rem_euclid(now.round) && steady(d, track, &mut sets, &all[..to], k, now, duration) {
                begins.push(all[k].dts);
            }
        }
        before = now.map(|p| (k, p));
    }
    Some(begins)
}

/// The kind of the first picture unit in a packet.
fn first_kind(packet: &[u8], size: usize) -> Option<u8> {
    units(packet, size).into_iter().filter_map(|n| n.first().map(|b| b >> 1 & 0x3F)).find(|k| *k < 32)
}

/// Whether the pictures after the key frame `k` count as their times do, one for each.
fn steady(d: &mut Demuxer, track: usize, sets: &mut Sets, all: &[Stored], k: usize, key: &Place, duration: f64) -> bool {
    let mut seen = 0;
    for i in (k + 1..all.len()).take(8) {
        let Some(p) = d.start_of(track, i).and_then(|p| sets.place(&p)) else { return false };
        let apart = all[i].pts - all[k].pts;
        if (p.poc - key.poc).rem_euclid(p.round) != ((apart as f64 / duration).round() as i64).rem_euclid(p.round) {
            return false;
        }
        seen += 1;
    }
    seen > 0
}
