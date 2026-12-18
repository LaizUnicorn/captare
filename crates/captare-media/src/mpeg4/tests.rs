//! Against the reference ffmpeg (env `CAPTARE_REF_FFMPEG`), sample for sample with its plain C
//! code (`-cpuflags 0`): files its encoder makes, and streams made here out of random
//! macroblocks that obey the syntax. These use what the encoder never does: pictures that move
//! as a whole, codes that can be read from both ends, what only DivX and Xvid wrote. And damage:
//! never a panic, and FFmpeg's pictures wherever those don't depend on what its memory held.
//!
//! FFmpeg runs with one thread: with more it takes the field vectors of some B-pictures from the
//! wrong picture, other ones each time.

use super::{B, Decoder, I, P, S, tables as t};
use crate::demux::any::Demuxer;
use crate::filter::reftool::{self, RefFfmpeg};
use crate::mpeg12::tables::ZIGZAG;
use crate::mpeg12::tests::{Rng, Writer, damage, matroska, rounds, seed};

/// What was compared.
#[derive(Debug, Default)]
struct Used {
    kinds: [usize; 4],
    intra: usize,
    four: usize,
    fields: usize,
    global: usize,
    direct: usize,
    skipped: usize,
    escapes: [usize; 4],
    slices: usize,
    partitioned: usize,
    both_ways: usize,
    quarters: usize,
    same: usize,
    /// Those that depend on what FFmpeg's memory held.
    unsure: usize,
    resized: usize,
}

struct Stream {
    w: usize,
    h: usize,
    newer: bool,
    interlaced: bool,
    /// How many points say how pictures move, if they can, and how exact those are.
    sprites: Option<(usize, u32)>,
    qpel: bool,
    resync: bool,
    partitioned: bool,
    both_ways: bool,
    text: &'static str,
}

/// One picture being written.
struct Pic<'a> {
    s: &'a Stream,
    r: &'a mut Rng,
    u: &'a mut Used,
    /// The bits; with partitions: what comes first, then, last.
    w: [Writer; 3],
    kind: u8,
    q: i32,
    threshold: i32,
    f: [u32; 2],
    /// The macroblocks the picture after this one skips.
    after: &'a [bool],
    skips: Vec<bool>,
}

impl Stream {
    fn new(r: &mut Rng) -> Stream {
        let newer = !r.one_in(4);
        let sprites = (newer && r.one_in(3)).then(|| (r.below(4), r.below(4) as u32));
        let partitioned = r.one_in(3);
        const TEXTS: [&str; 10] = ["", "", "", "XviD0046", "XviD0012", "XviD0001", "DivX503b1393", "DivX501b481", "Lavc52.20.1", "Lavc56.60.100"];
        Stream {
            w: 2 + r.below(150),
            h: 2 + r.below(120),
            newer,
            interlaced: r.one_in(3),
            sprites,
            qpel: newer && r.one_in(2),
            resync: r.one_in(2),
            partitioned,
            both_ways: partitioned && r.one_in(2),
            text: TEXTS[r.below(TEXTS.len())],
        }
    }

    fn mbs(&self) -> [usize; 2] {
        [self.w.div_ceil(16), self.h.div_ceil(16)]
    }

    fn header(&self, r: &mut Rng) -> Vec<u8> {
        let mut w = Writer::default();
        let marker = |w: &mut Writer| w.put(1, 1);
        w.unit(0x00);
        w.unit(0x20);
        w.put(0, 1);
        w.put(1, 8);
        w.put(self.newer as u32, 1);
        if self.newer {
            w.put(5, 4);
            w.put(1, 3);
        }
        w.put(1, 4);
        // With B-pictures.
        w.put(0b1_0100, 5);
        w.put(0, 2);
        marker(&mut w);
        w.put(25, 16);
        marker(&mut w);
        w.put(0, 1);
        marker(&mut w);
        w.put(self.w as u32, 13);
        marker(&mut w);
        w.put(self.h as u32, 13);
        marker(&mut w);
        w.put(self.interlaced as u32, 1);
        w.put(1, 1);
        w.put(if self.sprites.is_some() { 2 } else { 0 }, if self.newer { 2 } else { 1 });
        if let Some((points, accuracy)) = self.sprites {
            w.put(points as u32, 6);
            w.put(accuracy, 2);
            w.put(0, 1);
        }
        w.put(0, 1);
        let mpeg_quant = r.one_in(2);
        w.put(mpeg_quant as u32, 1);
        if mpeg_quant {
            for _ in 0..2 {
                let given = r.one_in(2);
                w.put(given as u32, 1);
                if given {
                    let n = 1 + r.below(ZIGZAG.len());
                    for i in 0..n {
                        w.put(if i == 0 { 8 } else { 1 + r.below(60) as u32 }, 8);
                    }
                    if n < ZIGZAG.len() {
                        w.put(0, 8);
                    }
                }
            }
        }
        if self.newer {
            w.put(self.qpel as u32, 1);
        }
        w.put(1, 1);
        w.put(!self.resync as u32, 1);
        w.put(self.partitioned as u32, 1);
        if self.partitioned {
            w.put(self.both_ways as u32, 1);
        }
        if self.newer {
            w.put(0, 2);
        }
        w.put(0, 1);
        // As the standard has it: a 0, then ones.
        fill(&mut w);
        if !self.text.is_empty() {
            w.unit(0xB2);
            self.text.bytes().for_each(|b| w.put(b as u32, 8));
        }
        w.bytes()
    }
}

/// Ends a slice or a header.
fn fill(w: &mut Writer) {
    w.0.push(false);
    while !w.0.len().is_multiple_of(8) {
        w.0.push(true);
    }
}

fn vlc_lengths(len: &[u8]) -> Vec<(u16, u8)> {
    let mut next = 0u32;
    len.iter()
        .map(|&n| {
            let code = next >> (12 - n);
            next += 1 << (12 - n);
            (code as u16, n)
        })
        .collect()
}

/// Codes of coefficients: code, run, level, how many aren't the last.
type Table = (&'static [(u16, u8)], &'static [u8], &'static [u8], usize);

impl Pic<'_> {
    /// The macroblocks, from some on in slices of their own.
    fn macroblocks(&mut self, out: &mut Writer, time: u32) {
        let n = self.s.mbs().iter().product::<usize>();
        self.skips = vec![false; n];
        let mut at = 0;
        while at < n {
            if at > 0 {
                self.u.slices += 1;
                let zeros = match self.kind {
                    I => 16,
                    P | S => self.f[0] + 15,
                    _ => self.f[0].max(self.f[1]).max(2) + 15,
                };
                out.put(0, zeros);
                out.put(1, 1);
                out.put(at as u32, (usize::BITS - (n - 1).leading_zeros()).max(1));
                self.q = 1 + self.r.below(31) as i32;
                out.put(self.q as u32, 5);
                let more = self.kind != S && self.r.one_in(3);
                out.put(more as u32, 1);
                if more {
                    out.put(0b01, 2);
                    out.put(time, 5);
                    out.put(1, 1);
                    out.put(self.kind as u32 - 1, 2);
                    out.put(0, 3);
                    if self.kind != I {
                        out.put(self.f[0], 3);
                    }
                    if self.kind == B {
                        out.put(self.f[1], 3);
                    }
                }
            }
            let end = if self.s.resync && self.r.one_in(2) { at + 1 + self.r.below(n - at) } else { n };
            let first_q = self.q;
            let parts = self.s.partitioned && self.kind != B;
            // The quantizer before each macroblock's last part is that of the one before.
            let mut last_q = first_q;
            for mb in at..end {
                last_q = self.macroblock(mb, parts, last_q);
            }
            let [a, b, c] = std::mem::take(&mut self.w);
            out.0.extend(a.0);
            if parts {
                match self.kind {
                    I => out.put(0x6B001, 19),
                    _ => out.put(0x1F001, 17),
                }
                out.0.extend(b.0);
                out.0.extend(c.0);
            }
            fill(out);
            at = end;
        }
    }

    /// Writes a macroblock; gives the quantizer after it.
    fn macroblock(&mut self, at: usize, parts: bool, before: i32) -> i32 {
        // Where its kind, its luma blocks and its coefficients go.
        let (second, last) = if parts { (1, 2) } else { (0, 0) };
        if self.kind == B {
            self.between(at);
            return self.q;
        }
        let gmc = self.kind == S;
        if self.kind != I && self.r.one_in(4) {
            self.w[0].put(1, 1);
            self.skips[at] = !gmc;
            self.u.skipped += 1;
            self.u.global += gmc as usize;
            // (A skipped one leaves the quantizer as it is.)
            return if parts { self.q } else { before };
        }
        let chroma = self.r.below(4);
        let luma = self.r.below(16);
        let other_q = self.r.one_in(5);
        let intra = self.kind == I || self.r.one_in(5);
        let four = !intra && self.r.one_in(3);
        if self.kind == I {
            while self.r.one_in(20) {
                self.w[0].code(t::KIND_I[8]);
            }
            self.w[0].code(t::KIND_I[chroma + if other_q { 4 } else { 0 }]);
        } else {
            while self.r.one_in(20) {
                self.w[0].put(0, 1);
                self.w[0].code(t::KIND_P[20]);
            }
            self.w[0].put(0, 1);
            let kind = match (intra, four) {
                (true, _) => 4,
                (_, false) => 0,
                _ => 16,
            };
            self.w[0].code(t::KIND_P[chroma + kind + if other_q { 8 } else { 0 }]);
        }
        let q = if parts { before } else { self.q };
        if intra {
            self.u.intra += 1;
            if parts && self.kind == I {
                if other_q {
                    self.change_q(0);
                }
                (0..6).for_each(|n| self.dc(0, n));
            }
            let predicted = self.r.one_in(2);
            self.w[second].put(predicted as u32, 1);
            self.w[second].code(t::LUMA[luma]);
            if other_q && !(parts && self.kind == I) {
                self.change_q(second);
            }
            if parts && self.kind != I {
                (0..6).for_each(|n| self.dc(1, n));
            }
            if self.s.interlaced && !parts {
                let v = self.r.below(2) as u32;
                self.w[0].put(v, 1);
            }
            let dc_alone = q < self.threshold;
            for n in 0..6 {
                if dc_alone && !parts {
                    self.dc(0, n);
                }
                if (luma << 2 | chroma) << n & 32 != 0 {
                    self.coefs(last, true, if dc_alone { 0 } else { -1 }, parts && self.s.both_ways);
                }
            }
            return self.q;
        }
        let global = gmc && !four && self.r.one_in(2);
        if gmc && !four {
            self.w[0].put(global as u32, 1);
        }
        let write_luma = |p: &mut Self| {
            p.w[second].code(t::LUMA[luma ^ 15]);
            if other_q {
                p.change_q(second);
            }
        };
        if !parts {
            write_luma(self);
        }
        let mut fields = false;
        if self.s.interlaced && !parts {
            if (luma, chroma) != (0, 0) {
                let v = self.r.below(2) as u32;
                self.w[0].put(v, 1);
            }
            if !four && !global {
                fields = self.r.one_in(2);
                self.w[0].put(fields as u32, 1);
                if fields {
                    let v = self.r.below(4) as u32;
                    self.w[0].put(v, 2);
                }
            }
        }
        self.u.four += four as usize;
        self.u.fields += fields as usize;
        self.u.global += global as usize;
        if !global {
            for _ in 0..if four { 4 } else { 1 + fields as usize } {
                self.vector(self.f[0]);
            }
        }
        if parts {
            write_luma(self);
        }
        self.blocks(last, luma << 2 | chroma, parts && self.s.both_ways);
        self.q
    }

    fn blocks(&mut self, part: usize, coded: usize, both_ways: bool) {
        for n in 0..6 {
            if coded << n & 32 != 0 {
                self.coefs(part, false, -1, both_ways);
            }
        }
    }

    fn between(&mut self, at: usize) {
        if self.after[at] {
            return;
        }
        if self.r.one_in(4) {
            self.u.direct += 1;
            self.w[0].put(1, 1);
            return;
        }
        let coded = if self.r.one_in(3) { 0 } else { 1 + self.r.below(63) };
        let kind = self.r.below(4);
        let w = &mut self.w[0];
        w.put(0, 1);
        w.put((coded == 0) as u32, 1);
        w.put(1, kind as u32 + 1);
        if coded != 0 {
            w.put(coded as u32, 6);
            if kind != 0 {
                let change = self.r.one_in(4);
                w.put(change as u32, 1);
                if change {
                    let up = self.r.one_in(2);
                    w.put(up as u32, 1);
                    self.q = (self.q + if up { 2 } else { -2 }).clamp(1, 31);
                }
            }
        }
        let from = [kind & 1 != 0, matches!(kind, 1 | 2)];
        let mut fields = false;
        if self.s.interlaced {
            if coded != 0 {
                w.put(self.r.below(2) as u32, 1);
            }
            if kind != 0 {
                fields = self.r.one_in(2);
                w.put(fields as u32, 1);
                if fields {
                    from.iter().filter(|f| **f).for_each(|_| w.put(self.r.below(4) as u32, 2));
                }
            }
        }
        self.u.fields += fields as usize;
        if kind == 0 {
            self.u.direct += 1;
            self.vector(1);
        }
        for dir in (0..2).filter(|&dir| kind != 0 && from[dir]) {
            for _ in 0..1 + fields as usize {
                self.vector(self.f[dir]);
            }
        }
        self.blocks(0, coded, false);
    }

    fn change_q(&mut self, part: usize) {
        let i = self.r.below(4);
        self.w[part].put(i as u32, 2);
        self.q = (self.q + [-1, -2, 1, 2][i]).clamp(1, 31);
    }

    fn vector(&mut self, f: u32) {
        for _ in 0..2 {
            let i = if self.r.one_in(8) { self.r.below(33) } else { self.r.below(5) };
            self.w[0].code(t::VECTOR[i]);
            if i > 0 {
                let v = self.r.next();
                self.w[0].put(v & ((1 << f) - 1), f);
            }
        }
    }

    /// Mostly a little: one too far below ends the slice.
    fn dc(&mut self, part: usize, n: usize) {
        let size = if self.r.one_in(60) { self.r.below(10) } else { self.r.below(4) };
        self.w[part].code(if n < 4 { t::DC_LUMA } else { t::DC_CHROMA }[size]);
        let v = self.r.next();
        self.w[part].put(v & ((1 << size) - 1), size as u32);
        if size > 8 {
            self.w[part].put(1, 1);
        }
    }

    fn coefs(&mut self, part: usize, intra: bool, mut i: i32, both_ways: bool) {
        let (codes, runs, levels, not_last): Table = match (both_ways, intra) {
            (false, true) => (&t::INTRA, &t::INTRA_RUN, &t::INTRA_LEVEL, 67),
            (false, false) => (&t::INTER, &t::INTER_RUN, &t::INTER_LEVEL, 58),
            (true, true) => (&t::INTRA_BOTH, &t::INTRA_BOTH_RUN, &t::INTRA_BOTH_LEVEL, 103),
            (true, false) => (&t::INTER_BOTH, &t::INTER_BOTH_RUN, &t::INTER_BOTH_LEVEL, 103),
        };
        let n = runs.len();
        let (w, r) = (&mut self.w[part], &mut *self.r);
        let mut left = if r.one_in(3) { r.below(40) } else { r.below(6) };
        loop {
            let last = left == 0 || i >= 61;
            left = left.saturating_sub(1);
            let room = if last { 63 } else { 62 } - i - 1;
            let pick = if last { not_last + r.below(n - not_last) } else { r.below(not_last) };
            let (run, level) = (runs[pick] as i32, levels[pick]);
            // A longer run than the codes have for this level.
            let longest = (0..n).filter(|&k| (k >= not_last) == last && levels[k] == level).map(|k| runs[k] as i32).max().unwrap_or(0);
            let how = if r.one_in(3) { 1 + r.below(3) } else { 0 };
            if both_ways && how > 0 {
                w.code(codes[n]);
                w.put(1, 1);
                w.put(last as u32, 1);
                let run = r.below(room as usize + 1);
                w.put(run as u32, 6);
                w.put(1, 1);
                let most = if r.one_in(4) { 2047 } else { 30 };
                w.put(1 + r.below(most) as u32, 11);
                w.put(0x10, 5);
                w.put(r.below(2) as u32, 1);
                i += run as i32 + 1;
            } else if how == 3 {
                w.code(codes[n]);
                w.put(0b11, 2);
                w.put(last as u32, 1);
                let run = r.below(room as usize + 1);
                w.put(run as u32, 6);
                w.put(1, 1);
                let most = if r.one_in(4) { 2047 } else { 30 };
                let level = 1 + r.below(most) as i32;
                w.put(if r.one_in(2) { level } else { -level } as u32 & 0xFFF, 12);
                w.put(1, 1);
                i += run as i32 + 1;
            } else {
                let longer = if how == 2 { longest + 1 } else { 0 };
                if run + longer > room {
                    // Another try.
                    left += !last as usize;
                    continue;
                }
                if how > 0 {
                    w.code(codes[n]);
                    w.put(if how == 1 { 0 } else { 0b10 }, how as u32);
                }
                w.code(codes[pick]);
                w.put(r.below(2) as u32, 1);
                i += run + longer + 1;
            }
            self.u.escapes[how] += 1;
            if last {
                return;
            }
        }
    }
}

/// A stream's header and packets.
fn stream(r: &mut Rng, u: &mut Used) -> (Stream, Vec<u8>, Vec<Vec<u8>>) {
    let s = Stream::new(r);
    let header = s.header(r);
    u.partitioned += s.partitioned as usize;
    u.both_ways += s.both_ways as usize;
    u.quarters += s.qpel as usize;
    let n = s.mbs().iter().product();
    let mut packets = Vec::new();
    // When each is shown, in 25ths, and the second the one before began.
    let (mut now, mut base, mut last_base) = (0u32, 0, 0);
    let mut after = vec![false; n];
    let mut write = |r: &mut Rng, kind: u8, time: u32, base: u32, after: &[bool]| {
        u.kinds[kind as usize - 1] += 1;
        let mut out = Writer::default();
        out.unit(0xB6);
        out.put(kind as u32 - 1, 2);
        (0..time / 25 - base).for_each(|_| out.put(1, 1));
        out.put(0b01, 2);
        out.put(time % 25, 5);
        out.put(0b11, 2);
        if matches!(kind, P | S) {
            out.put(r.below(2) as u32, 1);
        }
        let threshold = r.below(8);
        out.put(threshold as u32, 3);
        if s.interlaced {
            out.put(r.below(4) as u32, 2);
        }
        if let (S, Some((points, _))) = (kind, s.sprites) {
            for _ in 0..points {
                for _ in 0..2 {
                    let size = r.below(6);
                    out.code(vlc_lengths(&t::SPRITE_LEN)[size]);
                    out.put(r.next() & ((1 << size) - 1), size as u32);
                    out.put(1, 1);
                }
            }
        }
        let q = if r.one_in(2) { 1 + r.below(31) } else { 1 + r.below(6) } as i32;
        out.put(q as u32, 5);
        let most = if r.one_in(5) { 7 } else { 2 };
        let f = [1 + r.below(most) as u32, 1 + r.below(3) as u32];
        if kind != I {
            out.put(f[0], 3);
        }
        if kind == B {
            out.put(f[1], 3);
        }
        let mut p = Pic { s: &s, r, u, w: Default::default(), kind, q, threshold: t::DC_THRESHOLD[threshold] as i32, f: if kind == I { [1, 1] } else { f }, after, skips: Vec::new() };
        p.macroblocks(&mut out, time % 25);
        (out.bytes(), p.skips)
    };
    for i in 0..4 + r.below(5) {
        let between = if i == 0 { 0 } else { r.below(3) as u32 };
        let before = now;
        now += (i > 0) as u32 + between;
        let kind = if i == 0 || r.one_in(8) {
            I
        } else if s.sprites.is_some() && r.one_in(2) {
            S
        } else {
            P
        };
        let (data, skips) = write(r, kind, now, base, &after);
        packets.push(data);
        after = skips;
        (last_base, base) = (base, now / 25);
        for k in 0..between {
            packets.push(write(r, B, before + 1 + k, last_base, &after).0);
        }
    }
    let _ = last_base;
    (s, header, packets)
}

/// Our pictures of a file, each with whether it depends on what memory held before.
fn decode(path: &str) -> Vec<(Vec<u8>, [u32; 2], bool)> {
    let mut demux = Demuxer::open(path.as_ref()).unwrap().unwrap();
    let track = demux.tracks()[0].clone();
    let mut packets = Vec::new();
    while let Some((p, _)) = demux.next().unwrap() {
        packets.push(p.data);
    }
    let mut runs = [0, 0x1234_5678, 0x0BAD_CAFE, 0x7777_1111].map(|dirt| {
        let mut d = Decoder::new(track.codec_tag.as_bytes().try_into().unwrap_or_default(), &track.extradata);
        (d.dirt, d.all) = (dirt, true);
        let mut all: Vec<_> = packets.iter().enumerate().filter_map(|(i, p)| d.decode(p, i as i64)).collect();
        all.extend(d.finish());
        all.into_iter().map(|p| (p.planes.concat(), [p.width, p.height])).collect::<Vec<_>>()
    });
    let sure: Vec<bool> = (0..runs[0].len()).map(|i| runs.iter().all(|r| r[i].0 == runs[0][i].0)).collect();
    std::mem::take(&mut runs[0]).into_iter().zip(sure).map(|((d, size), sure)| (d, size, !sure)).collect()
}

/// Compares a file with FFmpeg; what differs.
fn compare(ff: &RefFfmpeg, path: &str, u: &mut Used) -> Result<(), String> {
    let ours = decode(path);
    let theirs = std::process::Command::new(&ff.exe)
        .args(["-v", "quiet", "-nostdin", "-cpuflags", "0", "-threads", "1", "-i", path, "-map", "0:v", "-fps_mode", "passthrough", "-f", "rawvideo", "-pix_fmt", "yuv420p", "-"])
        .output()
        .expect("run ffmpeg")
        .stdout;
    let Some(size) = ours.first().map(|p| p.0.len()) else {
        return if theirs.is_empty() { Ok(()) } else { Err(format!("{path}: nothing, FFmpeg gives {} bytes", theirs.len())) };
    };
    if ours.iter().any(|p| p.1 != ours[0].1) {
        // The ffmpeg program scales those that come later.
        u.resized += 1;
        return Ok(());
    }
    if ours.len() * size != theirs.len() {
        return Err(format!("{path}: {} pictures for {}", ours.len(), theirs.len() as f64 / size as f64));
    }
    for (i, ((a, [w, _], unsure), b)) in ours.iter().zip(theirs.chunks(size)).enumerate() {
        if a == b {
            u.same += 1;
        } else if *unsure {
            // Those after it are made of it.
            u.unsure += ours.len() - i;
            break;
        } else {
            let n = a.iter().zip(b).filter(|(a, b)| a != b).count();
            let at = a.iter().zip(b).position(|(a, b)| a != b).unwrap();
            return Err(format!("{path}: picture {i} of {} differs in {n} of {size}, first at {} {}: {} for {}", ours.len(), at % *w as usize, at / *w as usize, a[at], b[at]));
        }
    }
    Ok(())
}

fn finish(ff: &RefFfmpeg, files: usize, u: &Used, failed: &[String]) {
    eprintln!("{files} files, {u:?}");
    if let Some(keep) = std::env::var_os("CAPTARE_TEST_KEEP") {
        for f in std::fs::read_dir(ff.dir.path()).unwrap().flatten() {
            let _ = std::fs::copy(f.path(), std::path::Path::new(&keep).join(f.file_name()));
        }
    }
    assert!(failed.is_empty(), "{} differ:\n{}", failed.len(), failed.join("\n"));
}

#[test]
fn made_streams_like_ffmpeg_mpeg4() {
    let Some(ff) = reftool::ffmpeg() else { return };
    let mut r = Rng(seed());
    let mut u = Used::default();
    let mut failed = Vec::new();
    let files = 120 * rounds();
    for i in 0..files {
        let (s, header, packets) = stream(&mut r, &mut u);
        let f = matroska(&ff, &format!("{i}.mkv"), "V_MPEG4/ISO/ASP", [s.w, s.h], &header, &packets);
        if let Err(e) = compare(&ff, &f, &mut u) {
            failed.push(format!(
                "{e} ({}x{}, interlaced {}, sprites {:?}, qpel {}, resync {}, partitioned {}, both ways {}, {:?})",
                s.w, s.h, s.interlaced, s.sprites, s.qpel, s.resync, s.partitioned, s.both_ways, s.text
            ));
        }
    }
    finish(&ff, files, &u, &failed);
    assert!(u.unsure <= u.same / 20, "{u:?}");
}

/// Files of FFmpeg's encoder.
fn encoded(ff: &RefFfmpeg) -> Vec<String> {
    let kinds = [
        "-b:v 800k",
        "-bf 2 -q:v 2",
        "-bf 2 -q:v 31",
        "-bf 3 -flags +mv4+aic -b:v 500k -mbd rd -trellis 2",
        "-bf 2 -flags +qpel+mv4 -b:v 900k",
        "-bf 2 -mpeg_quant 1 -b:v 900k",
        "-bf 2 -flags +ilme+ildct -b:v 1500k",
        "-bf 2 -flags +ilme+ildct+qpel+mv4 -alternate_scan 1 -b:v 1500k",
        "-bf 2 -ps 400 -b:v 900k",
        "-bf 2 -data_partitioning 1 -ps 600 -b:v 900k",
    ];
    kinds
        .iter()
        .enumerate()
        .map(|(i, more)| {
            let size = ["352x288", "322x190", "176x144", "641x361"][i % 4];
            let f = ff.path(&format!("e{i}.mkv"));
            let src = format!("testsrc2=s={size}:r=25:d=1.2,noise=alls=12:allf=t,format=yuv420p");
            let mut args = vec!["-f", "lavfi", "-i", &src, "-c:v", "mpeg4"];
            args.extend(more.split_whitespace());
            args.push(&f);
            ff.run(&args);
            f
        })
        .collect()
}

#[test]
fn encoded_like_ffmpeg_mpeg4() {
    let Some(ff) = reftool::ffmpeg() else { return };
    let mut u = Used::default();
    let files = encoded(&ff);
    let failed: Vec<String> = files.iter().filter_map(|f| compare(&ff, f, &mut u).err()).collect();
    finish(&ff, files.len(), &u, &failed);
    assert!(u.unsure == 0 && u.same == 30 * files.len(), "{u:?}");
}

/// Broken packets give what FFmpeg gives for them, its concealment too.
#[test]
fn damage_like_ffmpeg_mpeg4() {
    let Some(ff) = reftool::ffmpeg() else { return };
    let mut r = Rng(seed() ^ 0x2545F4914F6CDD1D);
    let mut u = Used::default();
    let mut failed = Vec::new();
    let files = 120 * rounds();
    for i in 0..files {
        let (s, header, mut packets) = stream(&mut r, &mut Used::default());
        damage(&mut r, &mut packets);
        // No header by chance: the ffmpeg program would look at it before it decodes anything.
        for p in &mut packets {
            for i in 3..p.len() {
                if p[i - 3..i] == [0, 0, 1] && p[i] >> 4 == 2 {
                    p[i] |= 0x80;
                }
            }
        }
        let f = matroska(&ff, &format!("d{i}.mkv"), "V_MPEG4/ISO/ASP", [s.w, s.h], &header, &packets);
        if let Err(e) = compare(&ff, &f, &mut u) {
            failed.push(format!("{e} ({}x{}, interlaced {}, sprites {:?}, qpel {}, resync {}, partitioned {}, both ways {}, {:?})", s.w, s.h, s.interlaced, s.sprites, s.qpel, s.resync, s.partitioned, s.both_ways, s.text));
        }
    }
    for (i, f) in encoded(&ff).into_iter().enumerate() {
        for amount in ["300", "3000", "30000"] {
            let out = ff.path(&format!("n{i}_{amount}.mkv"));
            ff.run(&["-i", &f, "-c", "copy", "-bsf:v", &format!("noise=amount={amount}"), &out]);
            failed.extend(compare(&ff, &out, &mut u).err());
        }
    }
    finish(&ff, files, &u, &failed);
    assert!(u.same > 400, "{u:?}");
}

#[test]
fn anything_is_harmless_to_mpeg4() {
    let mut r = Rng(seed() ^ 77);
    let mut shown = 0;
    for _ in 0..300 * rounds() {
        let (_, mut header, mut packets) = stream(&mut r, &mut Used::default());
        for _ in 0..1 + r.below(4) {
            damage(&mut r, &mut packets);
        }
        if r.one_in(3) {
            let k = r.below(header.len());
            header[k] = r.next() as u8;
        }
        let tag = [*b"\0\0\0\0", *b"XVID", *b"DIVX", *b"3IV1", *b"MP4S", *b"WV1F", *b"UMP4"][r.below(7)];
        let mut d = Decoder::new(tag, &header);
        for (i, p) in packets.iter().enumerate() {
            if r.one_in(10) {
                d.flush();
            }
            shown += d.decode(p, i as i64).is_some() as usize;
        }
        d.finish();
    }
    eprintln!("{shown} pictures");
    assert!(shown > 500);
}

#[test]
#[ignore = "by hand: compares the files in CAPTARE_TEST_FILES"]
fn files_like_ffmpeg_mpeg4() {
    let Some(ff) = reftool::ffmpeg() else { return };
    let mut u = Used::default();
    for f in std::env::var("CAPTARE_TEST_FILES").unwrap_or_default().split(';').filter(|f| !f.is_empty()) {
        eprintln!("{f}: {:?}", compare(&ff, f, &mut u));
    }
    eprintln!("{u:?}");
}
