//! H.264 decoder configuration (avcC) from Annex B parameter sets, as FFmpeg's muxers build it
//! from an encoder's global header.
//!
//! Follows libavformat/avc.c (`ff_isom_write_avcc`, the start of `ff_avc_decode_sps`) and
//! libavcodec/golomb.h.
//!
//! Rust port of FFmpeg (LGPL-2.1-or-later), see NOTICE.

use anyhow::{Result, bail};

use crate::types::annexb_nals;

/// The NAL payload without emulation prevention bytes (00 00 03 -> 00 00).
pub fn rbsp(nal: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(nal.len());
    let mut zeros = 0;
    for &b in nal {
        if zeros >= 2 && b == 3 {
            zeros = 0;
            continue;
        }
        zeros = if b == 0 { zeros + 1 } else { 0 };
        out.push(b);
    }
    out
}

/// Emulation-prevention bytes put back in.
pub fn escape(d: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(d.len() + 8);
    let mut zeros = 0;
    for &b in d {
        if zeros >= 2 && b <= 3 {
            out.push(3);
            zeros = 0;
        }
        zeros = if b == 0 { zeros + 1 } else { 0 };
        out.push(b);
    }
    out
}

/// A bit reader with exp-Golomb codes.
struct Bits<'a> {
    b: &'a [u8],
    pos: usize,
}

impl Bits<'_> {
    fn bit(&mut self) -> u32 {
        let v = self.b.get(self.pos / 8).map_or(0, |x| (x >> (7 - self.pos % 8)) & 1) as u32;
        self.pos += 1;
        v
    }

    fn bits(&mut self, n: u32) -> u32 {
        (0..n).fold(0, |a, _| (a << 1) | self.bit())
    }

    fn ue(&mut self) -> u32 {
        let mut zeros = 0;
        while self.bit() == 0 && zeros < 32 {
            zeros += 1;
        }
        if zeros >= 32 {
            return u32::MAX;
        }
        ((1u64 << zeros) - 1 + self.bits(zeros) as u64) as u32
    }

    fn se(&mut self) -> i32 {
        let v = self.ue() as i64;
        (if v & 1 == 1 { (v + 1) / 2 } else { -(v / 2) }) as i32
    }
}

/// chroma_format_idc, bit_depth_luma, bit_depth_chroma of an SPS NAL (header byte first).
pub fn sps_format(sps: &[u8]) -> Result<(u32, u32, u32)> {
    let r = rbsp(sps);
    if r.len() < 4 {
        bail!("an SPS too short");
    }
    let mut g = Bits { b: &r[1..], pos: 0 };
    let profile = g.bits(8);
    g.bits(8); // constraint flags + reserved
    g.bits(8); // level
    g.ue(); // id
    if matches!(profile, 100 | 110 | 122 | 244 | 44 | 83 | 86 | 118 | 128 | 138 | 139 | 134 | 135 | 144) {
        let chroma = g.ue();
        if chroma == 3 {
            g.bit();
        }
        let luma = g.ue().saturating_add(8);
        let chroma_depth = g.ue().saturating_add(8);
        if chroma > 3 || luma > 14 || chroma_depth > 14 {
            bail!("an SPS with an impossible format");
        }
        // The scaling lists that follow are not needed here; parse them to be sure the SPS
        // is whole, as FFmpeg does.
        g.bit();
        if g.bit() == 1 {
            for i in 0..if chroma != 3 { 8 } else { 12 } {
                if g.bit() == 0 {
                    continue;
                }
                let (mut last, mut next) = (8i32, 8i32);
                for _ in 0..if i < 6 { 16 } else { 64 } {
                    if next != 0 {
                        next = last.wrapping_add(g.se()) & 0xff;
                    }
                    last = if next == 0 { last } else { next };
                }
            }
        }
        Ok((chroma, luma, chroma_depth))
    } else {
        Ok((1, 8, 8))
    }
}

/// avcC from Annex B SPS/PPS (as `ff_isom_write_avcc`); data already in avcC form is returned
/// as it is.
pub fn avcc(extradata: &[u8]) -> Result<Vec<u8>> {
    if extradata.len() <= 6 {
        bail!("no H.264 parameter sets");
    }
    if !(extradata.starts_with(&[0, 0, 0, 1]) || extradata.starts_with(&[0, 0, 1])) {
        return Ok(extradata.to_vec());
    }
    let (mut sps, mut pps, mut ext) = (Vec::new(), Vec::new(), Vec::new());
    let (mut nsps, mut npps, mut next) = (0u32, 0u32, 0u32);
    let mut first_sps: Option<Vec<u8>> = None;
    for nal in annexb_nals(extradata) {
        if nal.is_empty() {
            continue;
        }
        let (list, n, max) = match nal[0] & 0x1f {
            7 => (&mut sps, &mut nsps, 32),
            8 => (&mut pps, &mut npps, 256),
            13 => (&mut ext, &mut next, 256),
            _ => continue,
        };
        *n += 1;
        if nal.len() > u16::MAX as usize || *n >= max {
            bail!("too many or too large H.264 parameter sets");
        }
        if nal[0] & 0x1f == 7 && first_sps.is_none() {
            first_sps = Some(nal.to_vec());
        }
        list.extend_from_slice(&(nal.len() as u16).to_be_bytes());
        list.extend_from_slice(nal);
    }
    let Some(s) = first_sps.filter(|s| s.len() >= 4 && sps.len() >= 6) else { bail!("no H.264 SPS") };
    if pps.is_empty() {
        bail!("no H.264 PPS");
    }
    let mut out = vec![1, s[1], s[2], s[3], 0xff, 0xe0 | nsps as u8];
    out.extend_from_slice(&sps);
    out.push(npps as u8);
    out.extend_from_slice(&pps);
    if !matches!(s[1], 66 | 77 | 88) {
        let (chroma, luma, cdepth) = sps_format(&s)?;
        out.push(0xfc | chroma as u8);
        out.push(0xf8 | (luma - 8) as u8);
        out.push(0xf8 | (cdepth - 8) as u8);
        out.push(next as u8);
        out.extend_from_slice(&ext);
    }
    Ok(out)
}

/// The first piece of a picture in an MP4's or Matroska's packet.
fn first_slice<'a>(avcc: &[u8], data: &'a [u8]) -> Option<&'a [u8]> {
    let (size, _) = as_stream(avcc)?;
    let mut b = data;
    while let Some(len) = b.get(..size) {
        let len = len.iter().fold(0usize, |l, x| l << 8 | *x as usize);
        if matches!(b.get(size)? & 31, 1..=5) {
            return Some(&b[size..]);
        }
        b = b.get(size.checked_add(len)?..)?;
    }
    None
}

/// Whether an MP4's or Matroska's packet has an IDR picture: one that needs nothing before it.
pub fn is_idr(avcc: &[u8], data: &[u8]) -> bool {
    first_slice(avcc, data).is_some_and(|s| s[0] & 31 == 5)
}

/// Whether it has a B-picture.
pub fn is_b(avcc: &[u8], data: &[u8]) -> bool {
    first_slice(avcc, data).is_some_and(b_slice)
}

/// Whether a NAL unit with the first piece of a picture is of a B-picture.
pub fn b_slice(unit: &[u8]) -> bool {
    let bits: Vec<bool> = unit.iter().skip(1).take(2).flat_map(|b| (0..8).rev().map(move |i| b >> i & 1 == 1)).collect();
    // `first_mb_in_slice` is 0, which is a single 1; then the kind: 1 is 010, and 6 is 00111.
    bits.first() == Some(&true) && (bits[1..].starts_with(&[false, true, false]) || bits[1..].starts_with(&[false, false, true, true, true]))
}

/// Whether a NAL unit with the first piece of a picture is of an I-picture: kind 2 is 011, and 7
/// is 0001000.
pub fn i_slice(unit: &[u8]) -> bool {
    let bits: Vec<bool> = unit.iter().skip(1).take(2).flat_map(|b| (0..8).rev().map(move |i| b >> i & 1 == 1)).collect();
    bits.first() == Some(&true) && (bits[1..].starts_with(&[false, true, true]) || bits[1..].starts_with(&[false, false, false, true, false, false, false]))
}

/// How MP4 and Matroska H.264 is written as a stream (Annex B): the size of the lengths in front
/// of its units, and its parameter sets with start codes. `None` when it already is one.
pub fn as_stream(avcc: &[u8]) -> Option<(usize, Vec<u8>)> {
    if avcc.first() != Some(&1) {
        return None;
    }
    let size = (*avcc.get(4)? & 3) as usize + 1;
    let (mut sets, mut at) = (Vec::new(), 5);
    for mask in [0x1F, 0xFF] {
        let n = avcc.get(at)? & mask;
        at += 1;
        for _ in 0..n {
            let len = u16::from_be_bytes([*avcc.get(at)?, *avcc.get(at + 1)?]) as usize;
            sets.extend_from_slice(&[0, 0, 0, 1]);
            sets.extend_from_slice(avcc.get(at + 2..at + 2 + len)?);
            at += 2 + len;
        }
    }
    Some((size, sets))
}

/// A packet so written. A key frame's get the parameter sets before its first picture's units,
/// as FFmpeg's h264_mp4toannexb does: after an access unit delimiter, which must come first (a
/// decoder may take what is before it for a picture of its own and lose the key frame), and not
/// where the packet has its own.
pub fn packet_as_stream(data: &[u8], size: usize, sets: &[u8], key: bool) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len() + sets.len() + 16);
    let nals = crate::types::length_nals(data, size);
    let own = nals.iter().take_while(|n| !matches!(n.first().map(|b| b & 0x1F), Some(1..=5))).any(|n| n.first().is_some_and(|b| b & 0x1F == 7));
    let mut put = !key || own;
    for nal in nals {
        if !put && !matches!(nal.first().map(|b| b & 0x1F), Some(9)) {
            out.extend_from_slice(sets);
            put = true;
        }
        out.extend_from_slice(&[0, 0, 0, 1]);
        out.extend_from_slice(nal);
    }
    if !put {
        out.extend_from_slice(sets);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_avcc_like_ffmpeg() {
        // x264 High profile 4:2:0 8-bit headers (SPS + PPS), as an encoder's global header.
        let sps = [0x67, 0x64, 0x00, 0x1f, 0xac, 0xd9, 0x40, 0x50, 0x05, 0xbb, 0x01, 0x10, 0x00, 0x00, 0x03, 0x00, 0x10, 0x00, 0x00, 0x03, 0x03, 0xc0, 0xf1, 0x83, 0x19, 0x60];
        let pps = [0x68, 0xeb, 0xe3, 0xcb, 0x22, 0xc0];
        let mut annexb = vec![0, 0, 0, 1];
        annexb.extend_from_slice(&sps);
        annexb.extend_from_slice(&[0, 0, 0, 1]);
        annexb.extend_from_slice(&pps);
        let a = avcc(&annexb).unwrap();
        let mut want = vec![1, 0x64, 0x00, 0x1f, 0xff, 0xe1, 0, sps.len() as u8];
        want.extend_from_slice(&sps);
        want.extend_from_slice(&[1, 0, pps.len() as u8]);
        want.extend_from_slice(&pps);
        want.extend_from_slice(&[0xfd, 0xf8, 0xf8, 0]);
        assert_eq!(a, want);
        // Already avcC: untouched.
        assert_eq!(avcc(&a).unwrap(), a);
        assert!(avcc(&[0, 0, 0, 1, 0x68, 1, 2, 3]).is_err());
        assert_eq!(rbsp(&[1, 0, 0, 3, 1, 0, 0, 3]), vec![1, 0, 0, 1, 0, 0]);
    }
}
