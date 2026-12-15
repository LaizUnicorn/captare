//! Tests only: x264 writes its version into every stream it makes, as an SEI message
//! ("x264 - core 165 r3223 0480cb0 - H.264/MPEG-4 AVC codec - ... - options: ..."). An x264
//! built outside its git tree (as in the FFmpeg-Builds reference for Linux) leaves the
//! revision out ("x264 - core 165 - H.264/..."), so a comparison with such a reference differs
//! by those bytes alone. This takes the revision out of x264's SEI and nothing else: the core
//! number, the options and every other NAL unit stay as they are, and anything shaped
//! differently is left alone so that it still shows up as a difference.

/// The `asm` level to compare x264 with a reference at `width`, for both sides; `None` is
/// what the processor has. The reference's x264 isn't repeatable with AVX-512 at widths that
/// aren't a multiple of 8 macroblocks: its mbtree_propagate_list takes in memory past the end
/// of a row (Captare's build leaves that function out, see captare-codecs/build/x264.rs).
pub(crate) fn asm(width: u32) -> Option<&'static str> {
    (!width.div_ceil(16).is_multiple_of(8)).then_some("AVX2")
}

/// Say in the test output whether `what`, compared with all the processor has, covered
/// AVX-512. Written past the test harness, which hides what passing tests print.
pub(crate) fn note_avx512(what: &str) {
    use std::io::Write;
    // What x264 asks for (common/cpu.c).
    #[cfg(target_arch = "x86_64")]
    let has = is_x86_feature_detected!("avx512f") && is_x86_feature_detected!("avx512bw") && is_x86_feature_detected!("avx512cd") && is_x86_feature_detected!("avx512dq") && is_x86_feature_detected!("avx512vl");
    #[cfg(not(target_arch = "x86_64"))]
    let has = false;
    let says = if has { "identical to FFmpeg's with AVX-512" } else { "AVX-512 NOT COVERED: this processor has none; identical to FFmpeg's without it" };
    let _ = writeln!(std::io::stderr(), "x264 {what}: {says}");
}

/// x264's user-data SEI UUID (`x264_sei_version_write`).
const X264_UUID: [u8; 16] = [0xdc, 0x45, 0xe9, 0xbd, 0xe6, 0xd9, 0x48, 0xb7, 0x96, 0x2c, 0xd8, 0x20, 0xd9, 0x23, 0xee, 0xef];

/// A packet of length-prefixed NAL units (MP4, Matroska: 4-byte lengths) without the revision.
pub(crate) fn avcc(packet: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(packet.len());
    let mut p = 0;
    while p + 4 <= packet.len() {
        let n = u32::from_be_bytes(packet[p..p + 4].try_into().unwrap()) as usize;
        let Some(nal) = packet.get(p + 4..p + 4 + n) else { break };
        let nal = nal_without_revision(nal);
        out.extend_from_slice(&(nal.len() as u32).to_be_bytes());
        out.extend_from_slice(&nal);
        p += 4 + n;
    }
    out.extend_from_slice(&packet[p.min(packet.len())..]);
    out
}

/// An Annex B stream (start codes) without the revision.
pub(crate) fn annex_b(stream: &[u8]) -> Vec<u8> {
    // Split at 00 00 01, keeping each start code (and a leading zero of 00 00 00 01) with
    // the bytes before the NAL unit.
    let mut starts = Vec::new();
    let mut i = 0;
    while i + 3 <= stream.len() {
        if stream[i] == 0 && stream[i + 1] == 0 && stream[i + 2] == 1 {
            starts.push(i + 3);
            i += 3;
        } else {
            i += 1;
        }
    }
    let mut out = Vec::with_capacity(stream.len());
    let mut done = 0;
    for (k, &s) in starts.iter().enumerate() {
        out.extend_from_slice(&stream[done..s]);
        let mut end = starts.get(k + 1).map_or(stream.len(), |&n| n - 3);
        // the zero of a following 4-byte start code (and trailing zeros) is not the NAL's
        while end > s && stream[end - 1] == 0 && starts.get(k + 1).is_some() {
            end -= 1;
        }
        out.extend_from_slice(&nal_without_revision(&stream[s..end]));
        done = end;
    }
    out.extend_from_slice(&stream[done..]);
    out
}

fn nal_without_revision(nal: &[u8]) -> Vec<u8> {
    if nal.first().map(|b| b & 0x1f) != Some(6) {
        return nal.to_vec();
    }
    let rbsp = unescape(&nal[1..]);
    // sei_message(): payload type, payload size (each 0xFF-extended), payload
    let mut p = 0;
    let mut msgs = Vec::new();
    while p < rbsp.len() && !(rbsp[p] == 0x80 && p + 1 == rbsp.len()) {
        let (mut ty, mut size) = (0usize, 0usize);
        while rbsp.get(p) == Some(&0xff) {
            ty += 255;
            p += 1;
        }
        let Some(&b) = rbsp.get(p) else { return nal.to_vec() };
        ty += b as usize;
        p += 1;
        while rbsp.get(p) == Some(&0xff) {
            size += 255;
            p += 1;
        }
        let Some(&b) = rbsp.get(p) else { return nal.to_vec() };
        size += b as usize;
        p += 1;
        let Some(payload) = rbsp.get(p..p + size) else { return nal.to_vec() };
        msgs.push((ty, payload.to_vec()));
        p += size;
    }
    let tail = rbsp[p..].to_vec();
    let mut changed = false;
    for (ty, payload) in &mut msgs {
        if *ty == 5 && payload.len() > 16 && payload[..16] == X264_UUID
            && let Some(text) = without_revision(&payload[16..])
        {
            payload.truncate(16);
            payload.extend_from_slice(&text);
            changed = true;
        }
    }
    if !changed {
        return nal.to_vec();
    }
    let mut rbsp = Vec::new();
    for (ty, payload) in &msgs {
        for mut v in [*ty, payload.len()] {
            while v >= 255 {
                rbsp.push(0xff);
                v -= 255;
            }
            rbsp.push(v as u8);
        }
        rbsp.extend_from_slice(payload);
    }
    rbsp.extend_from_slice(&tail);
    let mut out = vec![nal[0]];
    out.extend_from_slice(&escape(&rbsp));
    out
}

/// "x264 - core N <revision> - H.264/..." to "x264 - core N - H.264/...", where the revision is
/// "rNNNN <commit>"; None for any other text.
fn without_revision(text: &[u8]) -> Option<Vec<u8>> {
    let s = std::str::from_utf8(text).ok()?;
    let rest = s.strip_prefix("x264 - core ")?;
    let digits = rest.find(|c: char| !c.is_ascii_digit())?;
    let (core, after) = rest.split_at(digits);
    if core.is_empty() {
        return None;
    }
    let after = after.strip_prefix(' ')?;
    if after.starts_with("- H.264/MPEG-4 AVC codec") {
        return Some(text.to_vec());
    }
    let (rev, tail) = after.split_once(' ')?;
    let (commit, tail) = tail.split_once(' ')?;
    let rev_ok = rev.len() > 1 && rev.starts_with('r') && rev[1..].bytes().all(|b| b.is_ascii_digit());
    let commit_ok = !commit.is_empty() && commit.bytes().all(|b| b.is_ascii_hexdigit() || b == b'M');
    if !rev_ok || !commit_ok || !tail.starts_with("- H.264/MPEG-4 AVC codec") {
        return None;
    }
    Some(format!("x264 - core {core} {tail}").into_bytes())
}

/// The RBSP of a NAL unit's payload: emulation-prevention bytes (00 00 03) removed.
fn unescape(d: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(d.len());
    let mut zeros = 0;
    for &b in d {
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
fn escape(d: &[u8]) -> Vec<u8> {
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

#[cfg(test)]
mod tests {
    use super::*;

    fn sei(text: &str) -> Vec<u8> {
        let mut payload = X264_UUID.to_vec();
        payload.extend_from_slice(text.as_bytes());
        payload.push(0);
        let mut rbsp = Vec::new();
        for mut v in [5usize, payload.len()] {
            while v >= 255 {
                rbsp.push(0xff);
                v -= 255;
            }
            rbsp.push(v as u8);
        }
        rbsp.extend_from_slice(&payload);
        rbsp.push(0x80);
        let mut nal = vec![0x06];
        nal.extend_from_slice(&escape(&rbsp));
        nal
    }

    #[test]
    fn only_the_revision_goes() {
        let opts = " - H.264/MPEG-4 AVC codec - Copyleft 2003-2025 - http://www.videolan.org/x264.html - options: cabac=1 ref=3";
        let with = sei(&format!("x264 - core 165 r3223 0480cb0{opts}"));
        let without = sei(&format!("x264 - core 165{opts}"));
        assert_eq!(nal_without_revision(&with), without);
        assert_eq!(nal_without_revision(&without), without);
        // a different core, different options or another shape still differ
        assert_ne!(nal_without_revision(&sei(&format!("x264 - core 164 r3223 0480cb0{opts}"))), without);
        assert_ne!(nal_without_revision(&sei(&format!("x264 - core 165 r3223 0480cb0{opts} b=1"))), without);
        assert_eq!(nal_without_revision(&sei("x264 - core 165 something else")), sei("x264 - core 165 something else"));
        // in a packet and in a stream, beside other NAL units
        let idr = [0x65u8, 0x88, 0x84, 0x00, 0x00, 0x03, 0x01];
        let pack = |n: &[&[u8]]| n.iter().flat_map(|x| [&(x.len() as u32).to_be_bytes()[..], x].concat()).collect::<Vec<u8>>();
        assert_eq!(avcc(&pack(&[&with, &idr])), pack(&[&without, &idr]));
        let stream = |n: &[&[u8]]| n.iter().flat_map(|x| [&[0u8, 0, 0, 1][..], x].concat()).collect::<Vec<u8>>();
        assert_eq!(annex_b(&stream(&[&with, &idr])), stream(&[&without, &idr]));
    }

    #[test]
    fn escaping_round_trips() {
        for d in [&[0u8, 0, 0, 0, 1, 0, 0, 2, 0, 0, 3, 5][..], &[1, 2, 3], &[0, 0], &[]] {
            assert_eq!(unescape(&escape(d)), d);
        }
    }
}
