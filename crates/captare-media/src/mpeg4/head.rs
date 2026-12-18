//! The headers of an MPEG-4 stream, and what its encoder is known to do wrong. Rust port of
//! FFmpeg (LGPL-2.1-or-later), see NOTICE: `mpeg4videodec.c`.

use std::sync::OnceLock;

use super::{B, I, P, S, tables};
use crate::mpeg12::{Bad, Bits, Vlc, tables::ZIGZAG};

pub const BUG_UMP4: u32 = 1;
/// Quarter samples as FFmpeg's encoder once rounded them.
pub const BUG_QUARTER: u32 = 2;
pub const BUG_CHROMA_QUARTER: u32 = 4;
pub const BUG_CHROMA_QUARTER_2: u32 = 8;
/// Vectors beyond the picture count from its real edge, not from that of its macroblocks.
pub const BUG_EDGE: u32 = 32;
pub const BUG_CHROMA_HALF: u32 = 64;
pub const BUG_DC_CLIP: u32 = 128;
/// FFmpeg's own scratch memory, shared between planes.
pub const BUG_EDGE_SHARED: u32 = 256;
/// The last byte of a slice isn't filled as it should be.
pub const BUG_NO_PADDING: u32 = 512;

const RECT: u32 = 0;
const BIN_ONLY: u32 = 2;
const GRAY: u32 = 3;

const STATIC_SPRITE: u32 = 1;
pub const GMC: u32 = 2;

/// Why there is no picture.
pub enum Stop {
    Bad,
    /// The packet says that nothing changes, or its picture cannot be placed.
    Skipped,
}

impl From<Bad> for Stop {
    fn from(_: Bad) -> Stop {
        Stop::Bad
    }
}

/// What the headers so far said.
pub struct Head {
    /// The codec's FourCC, in upper case.
    pub tag: [u8; 4],
    pub width: usize,
    pub height: usize,
    vo_type: u32,
    vol_control: bool,
    pub low_delay: bool,
    shape: u32,
    /// Ticks in a second, and bits of the ones a picture's header gives.
    ticks: i64,
    time_bits: usize,
    pub progressive: bool,
    pub sprites: u32,
    points: usize,
    /// Of sprites: halves, quarters, eighths or sixteenths of a sample.
    pub accuracy: u32,
    pub quant_precision: usize,
    pub mpeg_quant: bool,
    pub intra_matrix: [u16; 64],
    pub inter_matrix: [u16; 64],
    pub qpel: bool,
    trash: [usize; 3],
    pub resync: bool,
    pub partitioning: bool,
    pub both_ways: bool,
    new_pred: bool,
    scalability: bool,
    enhancement: bool,

    pub divx_version: i32,
    pub divx_build: i32,
    pub xvid_build: i32,
    pub lavc_build: i32,
    pub packed: bool,
    pub bugs: u32,
    pub padding_score: i32,

    /// Blocks of luma hold every other row. (It lasts until a macroblock says otherwise.)
    pub field_dct: bool,
    pub kind: u8,
    pub partitioned: bool,
    /// Means of samples are rounded down.
    pub down: bool,
    pub dc_threshold: i32,
    pub top_first: bool,
    pub alternate_scan: bool,
    pub f_code: usize,
    pub b_code: usize,
    pub qscale: i32,
    /// The whole picture's movement: luma's and chroma's start, the change from sample to
    /// sample and row to row, and how many points really define it.
    pub offset: [[i32; 2]; 2],
    pub delta: [[i32; 2]; 2],
    pub real_points: usize,
    /// The sample size vectors may point into.
    pub edge: [i32; 2],

    time_base: i64,
    last_time_base: i64,
    time: i64,
    last_anchor: i64,
    /// Times between the pictures around a B-picture, and from the first of them to it; the
    /// same in fields.
    pub pp: i32,
    pub pb: i32,
    pub pp_field: i32,
    pub pb_field: i32,
    frame_time: i64,
    pub pictures: u32,
    /// The last packet said that nothing changes.
    pub skipped: bool,
}

fn sprite_codes() -> &'static Vlc {
    static V: OnceLock<Vlc> = OnceLock::new();
    V.get_or_init(|| {
        let mut next = 0u32;
        let codes: Vec<(u16, u8)> = tables::SPRITE_LEN
            .iter()
            .map(|&len| {
                let code = next >> (12 - len);
                next += 1 << (12 - len);
                (code as u16, len)
            })
            .collect();
        Vlc::new(6, &codes, |i| i as i16)
    })
}

/// `get_xbits`: a number of `n` bits whose first says whether it is positive.
pub fn xbits(g: &mut Bits, n: usize) -> i32 {
    let v = g.get(n) as i32;
    if v >> (n - 1) == 1 { v } else { v - ((1 << n) - 1) }
}

/// `ROUNDED_DIV`
pub fn divide(a: i64, b: i64) -> i64 {
    (if a >= 0 { a + (b >> 1) } else { a - (b >> 1) }) / b
}

/// `sscanf`: the numbers found. In `how`, `%` is a number, a space any space, `*` anything up to
/// the next `b`, `?` a character.
fn scan(text: &[u8], how: &str) -> Vec<i32> {
    let mut t = text;
    let mut out = Vec::new();
    for c in how.bytes() {
        let spaces = |t: &[u8]| t.iter().take_while(|c| c.is_ascii_whitespace()).count();
        match c {
            b' ' => t = &t[spaces(t)..],
            b'*' => {
                let n = t.iter().take_while(|c| **c != b'b').count();
                if n == 0 {
                    break;
                }
                t = &t[n..];
            }
            b'?' => match t.split_first() {
                Some((c, _)) => out.push(*c as i32),
                None => break,
            },
            b'%' => {
                t = &t[spaces(t)..];
                let sign = matches!(t.first(), Some(b'+' | b'-')) as usize;
                let digits = t[sign..].iter().take_while(|c| c.is_ascii_digit()).count();
                if digits == 0 {
                    break;
                }
                let v = t[sign..sign + digits].iter().fold(0i64, |v, c| (v * 10 + (c - b'0') as i64).min(1 << 40));
                let v = if t[0] == b'-' { -v } else { v };
                out.push(v.clamp(i32::MIN as i64, i32::MAX as i64) as i32);
                t = &t[sign + digits..];
            }
            c if t.first() == Some(&c) => t = &t[1..],
            _ => break,
        }
    }
    out
}

fn marker(g: &mut Bits) -> bool {
    g.bit()
}

fn skip(g: &mut Bits, n: usize) {
    g.pos += n;
}

/// How many bits a number below `n` takes, at least one.
pub fn bits_below(n: usize) -> usize {
    (usize::BITS - (n.saturating_sub(1) | 1).leading_zeros()) as usize
}

impl Head {
    pub fn new(tag: [u8; 4]) -> Head {
        Head {
            tag: tag.map(|c| c.to_ascii_uppercase()),
            width: 0,
            height: 0,
            vo_type: 0,
            vol_control: false,
            low_delay: true,
            shape: RECT,
            ticks: 0,
            time_bits: 4,
            progressive: true,
            sprites: 0,
            points: 0,
            accuracy: 0,
            quant_precision: 5,
            mpeg_quant: false,
            intra_matrix: tables::INTRA_MATRIX,
            inter_matrix: tables::INTER_MATRIX,
            qpel: false,
            trash: [0; 3],
            resync: false,
            partitioning: false,
            both_ways: false,
            new_pred: false,
            scalability: false,
            enhancement: false,
            divx_version: -1,
            divx_build: -1,
            xvid_build: -1,
            lavc_build: -1,
            packed: false,
            bugs: 0,
            padding_score: 0,
            field_dct: false,
            kind: 0,
            partitioned: false,
            down: false,
            dc_threshold: 0,
            top_first: false,
            alternate_scan: false,
            f_code: 1,
            b_code: 1,
            qscale: 0,
            offset: [[0; 2]; 2],
            delta: [[0; 2]; 2],
            real_points: 0,
            edge: [0; 2],
            time_base: 0,
            last_time_base: 0,
            time: 0,
            last_anchor: 0,
            pp: 0,
            pb: 0,
            pp_field: 0,
            pb_field: 0,
            frame_time: 0,
            pictures: 0,
            skipped: false,
        }
    }

    /// `ff_mpeg4_parse_picture_header`: the headers up to a picture's own, after which `g` is at
    /// its first macroblock. Of the file's header (`alone`) there may be no picture.
    pub fn read(&mut self, g: &mut Bits, alone: bool) -> Result<(), Stop> {
        if &self.tag == b"WV1F" && g.show(24) == 0x575630 {
            skip(g, 24);
            if g.get(8) == 0xF0 {
                return self.picture(g);
            }
        }
        let mut code = 0xFFu32;
        let mut layers = false;
        loop {
            if g.left() <= 0 {
                return if g.d.len() == 1 && (self.divx_version >= 0 || self.xvid_build >= 0) || &self.tag == b"QMP4" {
                    Err(Stop::Skipped)
                } else if alone && g.left() == 0 {
                    Ok(())
                } else {
                    Err(Stop::Bad)
                };
            }
            code = code << 8 | g.get(8);
            match code {
                0x120..=0x12F => {
                    if layers {
                        continue;
                    }
                    layers = true;
                    self.layer(g)?;
                }
                0x1B2 => self.user_data(g),
                0x1B3 if g.show(23) != 0 => {
                    let (h, m) = (g.get(5) as i64, g.get(6) as i64);
                    marker(g);
                    self.time_base = g.get(6) as i64 + 60 * (m + 60 * h);
                    skip(g, 2);
                }
                0x1B6 => return self.picture(g),
                0x100..=0x1FF => {}
                _ => continue,
            }
            g.pos = g.pos.next_multiple_of(8);
            code = 0xFF;
        }
    }

    /// `decode_vol_header`
    fn layer(&mut self, g: &mut Bits) -> Result<(), Bad> {
        skip(g, 1);
        self.vo_type = g.get(8);
        if matches!(self.vo_type, 14 | 15) {
            // The studio profile: 10 bits, 4:2:2.
            return Err(Bad);
        }
        let version = if g.bit() {
            let v = g.get(4);
            skip(g, 3);
            v
        } else {
            1
        };
        if g.get(4) == 15 {
            skip(g, 16);
        }
        self.vol_control = g.bit();
        if self.vol_control {
            skip(g, 2);
            self.low_delay = g.bit();
            if g.bit() {
                skip(g, 15 + 1 + 15 + 1 + 15 + 1 + 3 + 11 + 1 + 15 + 1);
            }
        } else if self.pictures == 0 {
            self.low_delay = matches!(self.vo_type, 1 | 17);
        }
        self.shape = g.get(2);
        if self.shape == GRAY && version != 1 {
            skip(g, 4);
        }
        marker(g);
        self.ticks = g.get(16) as i64;
        if self.ticks == 0 {
            return Err(Bad);
        }
        self.time_bits = bits_below(self.ticks as usize);
        marker(g);
        if g.bit() {
            skip(g, self.time_bits);
        }
        self.frame_time = 0;
        if self.shape == BIN_ONLY {
            return Ok(());
        }
        if self.shape == RECT {
            marker(g);
            let w = g.get(13) as usize;
            marker(g);
            let h = g.get(13) as usize;
            marker(g);
            if w > 0 && h > 0 && !(self.width > 0 && &self.tag == b"MP4S") {
                (self.width, self.height) = (w, h);
            }
        }
        self.progressive = !g.bit();
        self.field_dct = false;
        skip(g, 1);
        self.sprites = g.get(if version == 1 { 1 } else { 2 });
        if matches!(self.sprites, STATIC_SPRITE | GMC) {
            if self.sprites == STATIC_SPRITE {
                skip(g, 4 * 14);
            }
            self.points = g.get(6) as usize;
            if self.points > 3 {
                self.points = 0;
                return Err(Bad);
            }
            self.accuracy = g.get(2);
            skip(g, 1);
            if self.sprites == STATIC_SPRITE {
                skip(g, 1);
            }
        }
        self.quant_precision = 5;
        if g.bit() {
            let n = g.get(4) as usize;
            skip(g, 4);
            if (3..=9).contains(&n) {
                self.quant_precision = n;
            }
        }
        self.mpeg_quant = g.bit();
        if self.mpeg_quant {
            (self.intra_matrix, self.inter_matrix) = (tables::INTRA_MATRIX, tables::INTER_MATRIX);
            for m in [&mut self.intra_matrix, &mut self.inter_matrix] {
                if !g.bit() {
                    continue;
                }
                let (mut last, mut ended) = (0, false);
                for &at in &ZIGZAG {
                    if !ended {
                        if g.left() < 8 {
                            return Err(Bad);
                        }
                        let v = g.get(8) as u16;
                        ended = v == 0;
                        if !ended {
                            last = v;
                        }
                    }
                    m[at as usize] = last;
                }
            }
        }
        self.qpel = version != 1 && g.bit();
        if g.left() < 4 {
            return Err(Bad);
        }
        let mut estimated = !g.bit();
        if estimated {
            let start = g.pos;
            estimated = self.estimation(g);
            if !estimated {
                g.pos = start;
            }
        }
        if !estimated {
            self.trash = [0; 3];
        }
        self.resync = !g.bit();
        self.partitioning = g.bit();
        if self.partitioning {
            self.both_ways = g.bit();
        }
        self.new_pred = false;
        if version != 1 {
            self.new_pred = g.bit();
            if self.new_pred {
                skip(g, 3);
            }
            skip(g, 1);
        }
        self.scalability = g.bit();
        if self.scalability {
            let start = g.pos;
            skip(g, 6);
            let factors: [u32; 4] = std::array::from_fn(|_| g.get(5));
            self.enhancement = g.bit();
            if factors.contains(&0) {
                self.scalability = false;
                g.pos = start;
            }
        }
        Ok(())
    }

    /// How many bits each picture has that say how hard it is to decode. False: no, it was
    /// something else.
    fn estimation(&mut self, g: &mut Bits) -> bool {
        // Which of I-, P- and B-pictures each bit is about, and how many bits it stands for.
        let mut some = |g: &mut Bits, of: &[(usize, usize)]| {
            for &(kind, n) in of {
                self.trash[kind] += n * g.bit() as usize;
            }
        };
        let method = g.get(2);
        if method >= 2 {
            return true;
        }
        if !g.bit() {
            some(g, &[(0, 8); 6]);
        }
        if !g.bit() {
            some(g, &[(0, 8), (1, 8), (1, 8), (0, 8)]);
        }
        if !marker(g) {
            return false;
        }
        if !g.bit() {
            some(g, &[(0, 8), (0, 8), (0, 8), (0, 4)]);
        }
        if !g.bit() {
            some(g, &[(1, 8), (1, 8), (2, 8), (1, 8), (1, 8), (1, 8)]);
        }
        if !marker(g) {
            return false;
        }
        if method == 1 {
            some(g, &[(0, 8), (1, 8)]);
        }
        true
    }

    /// `decode_user_data`: which encoder this is.
    fn user_data(&mut self, g: &mut Bits) {
        let mut text = Vec::new();
        while text.len() < 255 && g.left() > 0 && g.show(23) != 0 {
            text.push(g.get(8) as u8);
        }
        text.truncate(text.iter().position(|c| *c == 0).unwrap_or(text.len()));
        let mut divx = scan(&text, "DivX%Build%?");
        if divx.len() < 2 {
            divx = scan(&text, "DivX%b%?");
        }
        if divx.len() >= 2 {
            (self.divx_version, self.divx_build) = (divx[0], divx[1]);
            self.packed = divx.get(2) == Some(&(b'p' as i32));
        }
        let old = scan(&text, "FFmpe*b%");
        let older = scan(&text, "FFmpeg v%.%.% / libavcodec build: %");
        let now = scan(&text, "Lavc%.%.%");
        if old.len() == 1 {
            self.lavc_build = old[0];
        } else if older.len() == 4 {
            self.lavc_build = older[3];
        } else if now.len() == 3 {
            self.lavc_build = (now[0] & 0xFF) << 16 | (now[1] & 0xFF) << 8 | now[2] & 0xFF;
        } else if text == b"ffmpeg" {
            self.lavc_build = 4600;
        }
        if let [build] = scan(&text, "XviD%")[..] {
            self.xvid_build = build;
        }
    }

    /// `decode_vop_header`
    fn picture(&mut self, g: &mut Bits) -> Result<(), Stop> {
        self.kind = g.get(2) as u8 + 1;
        if self.kind == B && self.low_delay && !self.vol_control {
            self.low_delay = false;
        }
        self.partitioned = self.partitioning && self.kind != B;
        let mut seconds = 0;
        while g.left() > 0 && g.bit() {
            seconds += 1;
        }
        marker(g);
        let moves = self.kind == P || self.kind == S && self.sprites == GMC;
        if self.time_bits == 0 || g.show(self.time_bits + 1) & 1 == 0 {
            // No header came before.
            self.time_bits = (1..16)
                .find(|n| if moves { g.show(n + 6) & 0x37 == 0x30 } else { g.show(n + 5) & 0x1F == 0x18 })
                .unwrap_or(16);
        }
        let ticks = g.get(if &self.tag == b"3IV1" { 1 } else { self.time_bits }) as i64;
        if self.kind != B {
            self.last_time_base = self.time_base;
            self.time_base += seconds;
            self.time = self.time_base * self.ticks + ticks;
            if self.bugs & BUG_UMP4 != 0 && self.time < self.last_anchor {
                self.time_base += 1;
                self.time += self.ticks;
            }
            self.pp = (self.time - self.last_anchor) as u16 as i32;
            self.last_anchor = self.time;
        } else {
            self.time = (self.last_time_base + seconds) * self.ticks + ticks;
            self.pb = (self.pp as i64 - (self.last_anchor - self.time)) as u16 as i32;
            if self.pp <= self.pb || self.pb <= 0 || self.pp <= 0 {
                return Err(Stop::Skipped);
            }
            if self.frame_time == 0 {
                self.frame_time = (self.pb as i64).max(1);
            }
            let before = divide(self.last_anchor - self.pp as i64, self.frame_time);
            self.pp_field = ((divide(self.last_anchor, self.frame_time) - before) * 2) as u16 as i32;
            self.pb_field = ((divide(self.time, self.frame_time) - before) * 2) as u16 as i32;
            if self.pp_field <= self.pb_field || self.pb_field <= 1 {
                (self.pb_field, self.pp_field) = (2, 4);
                if !self.progressive {
                    return Err(Stop::Skipped);
                }
            }
        }
        marker(g);
        if !g.bit() {
            self.skipped = true;
            return Err(Stop::Skipped);
        }
        if self.new_pred {
            self.new_pred_header(g);
        }
        self.down = self.shape != BIN_ONLY && moves && g.bit();
        if self.shape != RECT {
            if self.sprites != STATIC_SPRITE || self.kind != I {
                skip(g, 13 * 4 + 3);
            }
            skip(g, 1);
            if g.bit() {
                skip(g, 8);
            }
        }
        if self.shape != BIN_ONLY {
            skip(g, self.trash[0] + if self.kind != I { self.trash[1] } else { 0 } + if self.kind == B { self.trash[2] } else { 0 });
            if g.left() < 3 {
                return Err(Stop::Bad);
            }
            self.dc_threshold = tables::DC_THRESHOLD[g.get(3) as usize] as i32;
            self.alternate_scan = false;
            if !self.progressive {
                self.top_first = g.bit();
                self.alternate_scan = g.bit();
            }
        }
        if self.kind == S {
            (self.offset, self.delta) = ([[0; 2]; 2], [[0; 2]; 2]);
            if matches!(self.sprites, STATIC_SPRITE | GMC) {
                self.sprite(g)?;
            }
        }
        (self.f_code, self.b_code) = (1, 1);
        if self.shape != BIN_ONLY {
            self.qscale = g.get(self.quant_precision) as i32;
            if self.qscale == 0 {
                return Err(Stop::Bad);
            }
            for (code, given) in [(&mut self.f_code, self.kind != I), (&mut self.b_code, self.kind == B)] {
                if given {
                    let v = g.get(3) as usize;
                    if v == 0 {
                        return Err(Stop::Bad);
                    }
                    *code = v;
                }
            }
            if !self.scalability {
                if self.shape != RECT && self.kind != I {
                    skip(g, 1);
                }
            } else {
                skip(g, 2 + self.enhancement as usize);
            }
        }
        // Encoders that don't say that they have no B-pictures.
        if self.vo_type == 0 && !self.vol_control && self.divx_version == -1 && self.pictures == 0 {
            self.low_delay = true;
        }
        self.pictures += 1;
        if self.bugs & BUG_EDGE != 0 {
            self.edge = [self.width as i32, self.height as i32];
        }
        Ok(())
    }

    /// The header of a slice after its marker, in a picture of `n` macroblocks: which one it
    /// begins with.
    pub fn packet(&mut self, g: &mut Bits, n: usize) -> Result<usize, Bad> {
        let mut more = self.shape != RECT && g.bit();
        let mb = g.get(bits_below(n)) as usize;
        if mb >= n || mb == 0 {
            return Err(Bad);
        }
        if self.shape != BIN_ONLY {
            let q = g.get(self.quant_precision) as i32;
            if q > 0 {
                self.qscale = q;
            }
        }
        if self.shape == RECT {
            more = g.bit();
        }
        if more {
            while g.left() > 0 && g.bit() {}
            skip(g, 1 + self.time_bits + 1 + 2);
            if self.shape != BIN_ONLY {
                skip(g, 3);
                if self.kind == S && self.sprites == GMC {
                    self.sprite(g)?;
                }
                skip(g, if self.kind != I { 3 } else { 0 } + if self.kind == B { 3 } else { 0 });
            }
        }
        if self.new_pred {
            self.new_pred_header(g);
        }
        Ok(mb)
    }

    /// `decode_new_pred`
    fn new_pred_header(&self, g: &mut Bits) {
        let n = (self.time_bits + 3).min(15);
        skip(g, n);
        if g.bit() {
            skip(g, n);
        }
        marker(g);
    }

    /// `mpeg4_decode_sprite_trajectory`: how the whole picture moves, from where up to three of
    /// its corners go.
    fn sprite(&mut self, g: &mut Bits) -> Result<(), Bad> {
        let a = 2i64 << self.accuracy;
        let rho = 3 - self.accuracy;
        let r = 16 / a;
        let (w, h) = (self.width as i64, self.height as i64);
        if w == 0 || h == 0 {
            return Err(Bad);
        }
        let divx_413 = self.divx_version == 500 && self.divx_build == 413;
        let mut d = [[0i64; 2]; 4];
        for d in d.iter_mut().take(self.points) {
            for (i, v) in d.iter_mut().enumerate() {
                let n = sprite_codes().get(g);
                if n > 0 {
                    *v = xbits(g, n as usize) as i64;
                }
                if i == 1 || !divx_413 {
                    marker(g);
                }
            }
        }
        let (mut alpha, mut beta) = (1u32, 0u32);
        while 1 << alpha < w {
            alpha += 1;
        }
        while 1 << beta < h {
            beta += 1;
        }
        let (w2, h2) = (1i64 << alpha, 1i64 << beta);
        let corners = [[0, 0], [w, 0], [0, h]];
        let at: [[i64; 2]; 3] = std::array::from_fn(|i| {
            std::array::from_fn(|c| {
                let d = d[0][c] + if i > 0 { d[i][c] } else { 0 };
                if divx_413 { a * corners[i][c] + d } else { (a >> 1) * (2 * corners[i][c] + d) }
            })
        });
        let [ox, oy] = at[0].map(|v| r * v);
        let moved = [
            [16 * w2 + divide((w - w2) * ox + w2 * (r * at[1][0] - 16 * w), w), divide((w - w2) * oy + w2 * r * at[1][1], w)],
            [divide((h - h2) * ox + h2 * r * at[2][0], h), 16 * h2 + divide((h - h2) * oy + h2 * (r * at[2][1] - 16 * h), h)],
        ]
        .map(|v| v.map(|v| v as i32 as i64));
        let (mut offset, mut delta, mut shift) = ([[0i64; 2]; 2], [[a, 0], [0, a]], [0u32; 2]);
        match self.points {
            0 => {}
            1 => offset = [at[0], at[0].map(|v| v >> 1 | v & 1)],
            2 => {
                let s = alpha + rho;
                let (x, y) = (moved[0][0] - ox, moved[0][1] - oy);
                offset[0] = at[0].map(|v| (v << s) + (1 << (s - 1)));
                offset[1] = [x - y + 2 * w2 * ox - 16 * w2 + (1 << (s + 1)), y + x + 2 * w2 * oy - 16 * w2 + (1 << (s + 1))];
                delta = [[x, -y], [y, x]];
                shift = [s, s + 2];
            }
            _ => {
                let least = alpha.min(beta);
                let (w3, h3) = (w2 >> least, h2 >> least);
                let s = alpha + beta + rho - least;
                for (i, o) in [ox, oy].into_iter().enumerate() {
                    delta[i] = [(moved[0][i] - o) * h3, (moved[1][i] - o) * w3];
                    offset[0][i] = (at[0][i] << s) + (1 << (s - 1));
                    offset[1][i] = delta[i][0] + delta[i][1] + 2 * w2 * h3 * o - 16 * w2 * h3 + (1 << (s + 1));
                }
                shift = [s, s + 2];
            }
        }
        if delta == [[a << shift[0], 0], [0, a << shift[0]]] {
            offset = [offset[0].map(|v| v >> shift[0]), offset[1].map(|v| v >> shift[1])];
            delta = [[a, 0], [0, a]];
            self.real_points = 1;
        } else {
            if shift[1] > 16 {
                return Err(Bad);
            }
            const MAX: i64 = i32::MAX as i64;
            let up = shift.map(|s| 16 - s);
            for i in 0..2 {
                if offset[0][i].abs() >= MAX >> up[0] || offset[1][i].abs() >= MAX >> up[1] || delta[0][i].abs() >= MAX >> up[0] || delta[1][i].abs() >= MAX >> up[0] {
                    return Err(Bad);
                }
            }
            offset = [offset[0].map(|v| v << up[0]), offset[1].map(|v| v << up[1])];
            delta = delta.map(|d| d.map(|v| v << up[0]));
            for i in 0..2 {
                let from = offset[0][i];
                for [x, y] in [delta[i], delta[i].map(|v| v - (a << 16))] {
                    let (x1, y1) = (x * (w + 16), y * (h + 16));
                    if [from + x1, from + y1, from + x1 + y1, x, y].iter().any(|v| v.abs() >= MAX) {
                        return Err(Bad);
                    }
                }
                if (delta[i][0] * (w + 16)).abs() >= MAX || (delta[i][1] * (h + 16)).abs() >= MAX {
                    return Err(Bad);
                }
            }
            self.real_points = self.points;
        }
        self.offset = offset.map(|v| v.map(|v| v as i32));
        self.delta = delta.map(|v| v.map(|v| v as i32));
        Ok(())
    }

    /// `ff_mpeg4_workaround_bugs`
    pub fn find_bugs(&mut self) {
        let unknown = |h: &Head| h.xvid_build == -1 && h.divx_version == -1 && h.lavc_build == -1;
        if unknown(self) && [b"XVID", b"XVIX", b"RMP4", b"ZMP4", b"SIPP"].contains(&&self.tag) {
            self.xvid_build = 0;
        }
        if unknown(self) && &self.tag == b"DIVX" && self.vo_type == 0 && !self.vol_control {
            self.divx_version = 400;
        }
        if self.xvid_build >= 0 && self.divx_version >= 0 {
            (self.divx_version, self.divx_build) = (-1, -1);
        }
        // Compared without a sign: -1 (not known) is more than anything.
        let (xvid, lavc, divx) = (self.xvid_build as u32, self.lavc_build as u32, self.divx_version);
        const WORST: i32 = 256 * 256 * 256 * 64;
        for (so, bug) in [
            (&self.tag == b"UMP4", BUG_UMP4),
            (divx >= 500 && self.divx_build < 1814 || xvid <= 1, BUG_CHROMA_QUARTER),
            (divx > 502 && self.divx_build < 1814, BUG_CHROMA_QUARTER_2),
            (xvid <= 12 || lavc < 4670 || (divx as u32) < 500, BUG_EDGE),
            (xvid <= 32 || lavc <= 4712, BUG_DC_CLIP),
            (lavc < 4653, BUG_QUARTER),
            (lavc & 0xFF >= 100 && lavc > 3621476 && lavc < 3752552 && !(3752037..=3752191).contains(&lavc), BUG_EDGE_SHARED),
            (divx >= 0, BUG_CHROMA_HALF),
        ] {
            if so {
                self.bugs |= bug;
            }
        }
        if xvid <= 3 || divx == 501 && self.divx_build == 20020416 {
            self.padding_score = WORST;
        }
    }
}
