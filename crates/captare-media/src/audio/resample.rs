//! Sample rate conversion and channel downmixing, as libswresample does it for float audio.
//!
//! Follows FFmpeg's libswresample/resample.c (`build_filter`, `resample_init`,
//! `multiple_resample`, `invert_initial_buffer`, `resample_flush`), resample_template.c
//! (`resample_common`, `resample_linear`), swresample.c (`resample`, `swr_convert`: input
//! buffering, the flush at end of stream, whether to resample before or after rematrixing)
//! and rematrix.c (`build_matrix` for the default layouts of 1-8 channels into stereo), with
//! libavutil/mathematics.c (`av_bessel_i0`) and rational.c (`av_reduce`). Settings are
//! swresample's defaults: 32 taps, phase shift 10, linear interpolation, exact rationals,
//! cutoff 0.97, Kaiser window with beta 9, float (FLTP) processing.
//!
//! Rust port of FFmpeg (LGPL-2.1-or-later), see NOTICE.

// Index loops kept as in the C code they follow.
#![allow(clippy::needless_range_loop, clippy::explicit_counter_loop)]

use anyhow::{Result, bail, ensure};

const FILTER_SIZE: i64 = 32;
const PHASE_SHIFT: u32 = 10;
const CUTOFF: f64 = 0.97;
const KAISER_BETA: f64 = 9.0;
/// `C_30DB`, stored by swresample's options as a float.
const MIX_LEVEL_30DB: f64 = std::f32::consts::FRAC_1_SQRT_2 as f64;

fn gcd(mut a: i64, mut b: i64) -> i64 {
    while b != 0 {
        (a, b) = (b, a % b);
    }
    a
}

/// `av_reduce()`: returns (num, den, exact).
fn av_reduce(num: i64, den: i64, max: i64) -> (i64, i64, bool) {
    let (mut a0n, mut a0d) = (0i64, 1i64);
    let (mut a1n, mut a1d) = (1i64, 0i64);
    let sign = (num < 0) ^ (den < 0);
    let g = gcd(num.abs(), den.abs());
    let (mut num, mut den) = (num.abs(), den.abs());
    if g != 0 {
        num /= g;
        den /= g;
    }
    if num <= max && den <= max {
        a1n = num;
        a1d = den;
        den = 0;
    }
    while den != 0 {
        let mut x = num / den;
        let next_den = num - den * x;
        let a2n = x * a1n + a0n;
        let a2d = x * a1d + a0d;
        if a2n > max || a2d > max {
            if a1n != 0 {
                x = (max - a0n) / a1n;
            }
            if a1d != 0 {
                x = x.min((max - a0d) / a1d);
            }
            if den * (2 * x * a1d + a0d) > num * a1d {
                (a1n, a1d) = (x * a1n + a0n, x * a1d + a0d);
            }
            break;
        }
        (a0n, a0d) = (a1n, a1d);
        (a1n, a1d) = (a2n, a2d);
        num = den;
        den = next_den;
    }
    (if sign { -a1n } else { a1n }, a1d, den == 0)
}

fn eval_poly(coeff: &[f64], x: f64) -> f64 {
    let mut sum = coeff[coeff.len() - 1];
    for i in (0..coeff.len() - 1).rev() {
        sum = sum * x + coeff[i];
    }
    sum
}

/// `av_bessel_i0()`.
#[allow(clippy::excessive_precision)]
fn bessel_i0(x: f64) -> f64 {
    const P1: [f64; 15] = [
        -2.2335582639474375249e+15,
        -5.5050369673018427753e+14,
        -3.2940087627407749166e+13,
        -8.4925101247114157499e+11,
        -1.1912746104985237192e+10,
        -1.0313066708737980747e+08,
        -5.9545626019847898221e+05,
        -2.4125195876041896775e+03,
        -7.0935347449210549190e+00,
        -1.5453977791786851041e-02,
        -2.5172644670688975051e-05,
        -3.0517226450451067446e-08,
        -2.6843448573468483278e-11,
        -1.5982226675653184646e-14,
        -5.2487866627945699800e-18,
    ];
    const Q1: [f64; 6] = [
        -2.2335582639474375245e+15,
        7.8858692566751002988e+12,
        -1.2207067397808979846e+10,
        1.0377081058062166144e+07,
        -4.8527560179962773045e+03,
        1.0,
    ];
    const P2: [f64; 7] = [
        -2.2210262233306573296e-04,
        1.3067392038106924055e-02,
        -4.4700805721174453923e-01,
        5.5674518371240761397e+00,
        -2.3517945679239481621e+01,
        3.1611322818701131207e+01,
        -9.6090021968656180000e+00,
    ];
    const Q2: [f64; 8] = [
        -5.5194330231005480228e-04,
        3.2547697594819615062e-02,
        -1.1151759188741312645e+00,
        1.3982595353892851542e+01,
        -6.0228002066743340583e+01,
        8.5539563258012929600e+01,
        -3.1446690275135491500e+01,
        1.0,
    ];
    if x == 0.0 {
        return 1.0;
    }
    let x = x.abs();
    if x <= 15.0 {
        let y = x * x;
        eval_poly(&P1, y) / eval_poly(&Q1, y)
    } else {
        let y = 1.0 / x - 1.0 / 15.0;
        let r = eval_poly(&P2, y) / eval_poly(&Q2, y);
        x.exp() / x.sqrt() * r
    }
}

/// The polyphase filter and stepping of `ResampleContext`.
#[derive(Debug, Clone)]
struct Polyphase {
    filter_length: usize,
    filter_alloc: usize,
    phase_count: i64,
    bank: Vec<f32>,
    src_incr: i64,
    dst_incr_div: i64,
    dst_incr_mod: i64,
    linear: bool,
}

impl Polyphase {
    fn new(in_rate: u32, out_rate: u32) -> Result<Polyphase> {
        let (in_rate, out_rate) = (in_rate as i64, out_rate as i64);
        let factor = (out_rate as f64 * CUTOFF / in_rate as f64).min(1.0);
        let mut phase_count: i64 = 1 << PHASE_SHIFT;
        let mut filter_length = ((FILTER_SIZE as f64 / factor).ceil() as i64).max(1) as usize;
        if filter_length > 1 {
            filter_length = (filter_length + 1) & !1;
        }
        let (exact, _, _) = av_reduce(out_rate, in_rate, i32::MAX as i64);
        if exact <= phase_count {
            phase_count = exact;
        }
        ensure!(FILTER_SIZE as f64 / factor <= (i32::MAX / 256) as f64, "resampling filter too long");
        let filter_alloc = (filter_length + 7) & !7;
        let mut bank = vec![0f32; filter_alloc * (phase_count as usize + 1)];
        build_filter(&mut bank, factor, filter_length, filter_alloc, phase_count as usize);
        let pc = phase_count as usize;
        bank.copy_within(0..filter_alloc - 1, filter_alloc * pc + 1);
        bank[filter_alloc * pc] = bank[filter_alloc - 1];

        let (mut src_incr, mut dst_incr, ok) = av_reduce(out_rate, in_rate * phase_count, (i32::MAX / 2) as i64);
        ensure!(ok || src_incr > 0, "unsupported resampling ratio {in_rate} -> {out_rate}");
        while dst_incr < 1 << 20 && src_incr < 1 << 20 {
            dst_incr *= 2;
            src_incr *= 2;
        }
        let dst_incr_div = dst_incr / src_incr;
        let dst_incr_mod = dst_incr % src_incr;
        Ok(Polyphase {
            filter_length,
            filter_alloc,
            phase_count,
            bank,
            src_incr,
            dst_incr_div,
            dst_incr_mod,
            linear: true,
        })
    }
}

/// `build_filter()` for float coefficients and the Kaiser window.
fn build_filter(bank: &mut [f32], factor: f64, tap_count: usize, alloc: usize, phase_count: usize) {
    use std::f64::consts::PI;
    let ph_nb = if phase_count % 2 == 1 { phase_count } else { phase_count / 2 + 1 };
    let center = (tap_count as i64 - 1) / 2;
    let factor = factor.min(1.0);
    let mut sin_lut = vec![0f64; ph_nb];
    if factor == 1.0 {
        for (ph, s) in sin_lut.iter_mut().enumerate() {
            *s = (PI * ph as f64 / phase_count as f64).sin() * if center & 1 == 1 { 1.0 } else { -1.0 };
        }
    }
    let mut tab = vec![0f64; tap_count + 1];
    let mut norm = 0f64;
    for ph in 0..ph_nb {
        let mut s = sin_lut[ph];
        for i in 0..tap_count {
            let x = PI * ((i as i64 - center) as f64 - ph as f64 / phase_count as f64) * factor;
            let mut y = if x == 0.0 {
                1.0
            } else if factor == 1.0 {
                s / x
            } else {
                x.sin() / x
            };
            let w = 2.0 * x / (factor * tap_count as f64 * PI);
            y *= bessel_i0(KAISER_BETA * (1.0 - w * w).max(0.0).sqrt());
            tab[i] = y;
            s = -s;
            if ph == 0 {
                norm += y;
            }
        }
        for i in 0..tap_count {
            bank[ph * alloc + i] = (tab[i] * 1.0 / norm) as f32;
        }
        if phase_count % 2 == 1 {
            continue;
        }
        for i in 0..tap_count {
            bank[(phase_count - ph) * alloc + tap_count - 1 - i] = bank[ph * alloc + i];
        }
    }
}

/// FFmpeg's channel bits (`AV_CH_*`), the positions a channel mask names.
pub mod ch {
    pub const FRONT_LEFT: u64 = 1 << 0;
    pub const FRONT_RIGHT: u64 = 1 << 1;
    pub const FRONT_CENTER: u64 = 1 << 2;
    pub const LOW_FREQUENCY: u64 = 1 << 3;
    pub const BACK_LEFT: u64 = 1 << 4;
    pub const BACK_RIGHT: u64 = 1 << 5;
    pub const FRONT_LEFT_OF_CENTER: u64 = 1 << 6;
    pub const FRONT_RIGHT_OF_CENTER: u64 = 1 << 7;
    pub const BACK_CENTER: u64 = 1 << 8;
    pub const SIDE_LEFT: u64 = 1 << 9;
    pub const SIDE_RIGHT: u64 = 1 << 10;
    pub const TOP_CENTER: u64 = 1 << 11;
    pub const TOP_FRONT_LEFT: u64 = 1 << 12;
    pub const TOP_FRONT_CENTER: u64 = 1 << 13;
    pub const TOP_FRONT_RIGHT: u64 = 1 << 14;
    pub const TOP_BACK_LEFT: u64 = 1 << 15;
    pub const TOP_BACK_CENTER: u64 = 1 << 16;
    pub const TOP_BACK_RIGHT: u64 = 1 << 17;
    pub const STEREO_LEFT: u64 = 1 << 29;
    pub const STEREO_RIGHT: u64 = 1 << 30;
    pub const LOW_FREQUENCY_2: u64 = 1 << 35;
    pub const TOP_SIDE_LEFT: u64 = 1 << 36;
    pub const TOP_SIDE_RIGHT: u64 = 1 << 37;
    pub const BOTTOM_FRONT_CENTER: u64 = 1 << 38;
    pub const BOTTOM_FRONT_LEFT: u64 = 1 << 39;
    pub const BOTTOM_FRONT_RIGHT: u64 = 1 << 40;
    pub const STEREO: u64 = FRONT_LEFT | FRONT_RIGHT;
    pub const SURROUND: u64 = STEREO | FRONT_CENTER;
    pub const STEREO_DOWNMIX: u64 = STEREO_LEFT | STEREO_RIGHT;

    /// `av_channel_layout_default`: the first layout of FFmpeg's list with `n` channels (0
    /// past 8: there FFmpeg's own list goes on, but Captare never mixes those down).
    pub fn default_layout(n: usize) -> u64 {
        match n {
            1 => FRONT_CENTER,
            2 => STEREO,
            3 => STEREO | LOW_FREQUENCY,                                  // 2.1
            4 => SURROUND | BACK_CENTER,                                  // 4.0
            5 => SURROUND | BACK_LEFT | BACK_RIGHT,                       // 5.0
            6 => SURROUND | LOW_FREQUENCY | BACK_LEFT | BACK_RIGHT,       // 5.1
            7 => SURROUND | LOW_FREQUENCY | BACK_CENTER | SIDE_LEFT | SIDE_RIGHT, // 6.1
            8 => SURROUND | LOW_FREQUENCY | BACK_LEFT | BACK_RIGHT | SIDE_LEFT | SIDE_RIGHT, // 7.1
            _ => 0,
        }
    }

    /// The positions a mask names, FFmpeg's way ("FL+FR+FC+LFE+FLC+FRC").
    pub fn describe(mask: u64) -> String {
        const NAMES: [&str; 41] = ["FL", "FR", "FC", "LFE", "BL", "BR", "FLC", "FRC", "BC", "SL", "SR", "TC", "TFL", "TFC", "TFR", "TBL", "TBC", "TBR", "", "", "", "", "", "", "", "", "", "", "", "DL", "DR", "WL", "WR", "SDL", "SDR", "LFE2", "TSL", "TSR", "BFC", "BFL", "BFR"];
        (0..64).filter(|b| mask >> b & 1 != 0).map(|b| NAMES.get(b).copied().filter(|n| !n.is_empty()).map_or_else(|| format!("USR{b}"), str::to_string)).collect::<Vec<_>>().join("+")
    }

    /// `ff_vorbis_ch_layouts`: Vorbis and Opus (mapping family 1) layouts, 1-8 channels.
    pub fn vorbis_layout(n: usize) -> u64 {
        match n {
            3 => SURROUND,
            4 => STEREO | BACK_LEFT | BACK_RIGHT,
            7 => SURROUND | LOW_FREQUENCY | SIDE_LEFT | SIDE_RIGHT | BACK_CENTER,
            n => default_layout(n),
        }
    }
}

/// `even()` in rematrix.c: no channel of a pair without the other.
fn even(mask: u64) -> bool {
    mask == 0 || mask & (mask - 1) != 0
}

/// swresample's matrix (`swr_build_matrix2` with the default centre and surround levels,
/// no LFE, no matrix encoding) from `in_ch` channels in the order of `in_mask`'s bits (0, or
/// a mask that names a different count: FFmpeg's default layout for the count) into stereo
/// (`rows[out][in]`); `None` when the counts are equal (no rematrixing). `maxval` is 1 when
/// swresample gives integer samples (it then scales the matrix so no output can clip) and
/// `INT_MAX` for float.
fn stereo_matrix(in_ch: usize, in_mask: u64, out_ch: usize, maxval: f64) -> Result<Option<Vec<Vec<f32>>>> {
    use ch::*;
    if in_ch == out_ch {
        return Ok(None);
    }
    if out_ch != 2 {
        bail!("mixing {in_ch} channels into {out_ch} is not supported (only stereo or unchanged)");
    }
    let mut in_mask = if in_mask != 0 && in_mask.count_ones() as usize == in_ch { in_mask } else { default_layout(in_ch) };
    ensure!(in_mask != 0, "{in_ch} input channels are not supported");
    // clean_layout: one channel that is not the centre is treated as mono
    if in_ch == 1 && in_mask != FRONT_CENTER {
        in_mask = FRONT_CENTER;
    }
    // clean_downmix: stereo downmix channels are mixed as stereo
    if in_mask == STEREO_DOWNMIX {
        in_mask = STEREO;
    }
    // sane_layout(in, mixed)
    let sane = in_mask & SURROUND != 0
        && [STEREO, SIDE_LEFT | SIDE_RIGHT, BACK_LEFT | BACK_RIGHT, FRONT_LEFT_OF_CENTER | FRONT_RIGHT_OF_CENTER, TOP_FRONT_LEFT | TOP_FRONT_RIGHT, TOP_BACK_LEFT | TOP_BACK_RIGHT, TOP_SIDE_LEFT | TOP_SIDE_RIGHT, BOTTOM_FRONT_LEFT | BOTTOM_FRONT_RIGHT]
            .iter()
            .all(|&pair| even(in_mask & pair));
    ensure!(sane, "the input channel layout {in_mask:#x} isn't supported");
    let out_mask = STEREO;
    let unaccounted = in_mask & !out_mask;
    let clev = MIX_LEVEL_30DB;
    let slev = MIX_LEVEL_30DB;
    let lfe_mix_level = 0.0f64;
    let sqrt1_2 = std::f64::consts::FRAC_1_SQRT_2;
    // what each input position adds to (left, right): build_matrix's branches for a stereo
    // output
    let to_lr = |c: u64| -> (f64, f64) {
        if c & in_mask & out_mask != 0 {
            return if c == FRONT_LEFT { (1.0, 0.0) } else { (0.0, 1.0) };
        }
        if c & unaccounted == 0 {
            return (0.0, 0.0);
        }
        match c {
            FRONT_CENTER => {
                let v = if in_mask & STEREO != 0 { clev } else { sqrt1_2 };
                (v, v)
            }
            BACK_CENTER => (slev * sqrt1_2, slev * sqrt1_2),
            BACK_LEFT | SIDE_LEFT | TOP_BACK_LEFT | TOP_SIDE_LEFT => (slev, 0.0),
            BACK_RIGHT | SIDE_RIGHT | TOP_BACK_RIGHT | TOP_SIDE_RIGHT => (0.0, slev),
            FRONT_LEFT_OF_CENTER | TOP_FRONT_LEFT | BOTTOM_FRONT_LEFT => (1.0, 0.0),
            FRONT_RIGHT_OF_CENTER | TOP_FRONT_RIGHT | BOTTOM_FRONT_RIGHT => (0.0, 1.0),
            TOP_FRONT_CENTER | BOTTOM_FRONT_CENTER => (clev, clev),
            TOP_BACK_CENTER | TOP_CENTER => (0.5, 0.5),
            LOW_FREQUENCY | LOW_FREQUENCY_2 => (lfe_mix_level * sqrt1_2, lfe_mix_level * sqrt1_2),
            // the others (wide, surround direct, ...) are not mixed into stereo by FFmpeg
            _ => (0.0, 0.0),
        }
    };
    let mut m = vec![vec![0f64; in_ch]; 2];
    for (j, bit) in (0..64).map(|b| 1u64 << b).filter(|b| in_mask & b != 0).enumerate() {
        let (l, r) = to_lr(bit);
        m[0][j] = l;
        m[1][j] = r;
    }
    let maxcoef = m.iter().map(|row| row.iter().map(|c| c.abs()).sum::<f64>()).fold(0.0, f64::max);
    if maxcoef > maxval {
        let div = maxcoef / maxval;
        for c in m.iter_mut().flatten() {
            *c /= div;
        }
    }
    Ok(Some(m.into_iter().map(|row| row.into_iter().map(|c| c as f32).collect()).collect()))
}

/// The matrix for float samples and FFmpeg's default layout of `in_ch` channels.
fn default_matrix(in_ch: usize, out_ch: usize) -> Result<Option<Vec<Vec<f32>>>> {
    stereo_matrix(in_ch, 0, out_ch, i32::MAX as f64)
}

/// Mixes interleaved audio of `in_ch` channels into stereo with swresample's default
/// matrix (centre and surrounds at -3 dB, LFE dropped; mono goes to both sides at -3 dB).
pub fn downmix_to_stereo(samples: &[f32], channels: usize) -> Result<Vec<f32>> {
    match default_matrix(channels, 2)? {
        None => Ok(samples.to_vec()),
        Some(m) => Ok(apply_matrix(&m, samples, channels)),
    }
}

fn apply_matrix(m: &[Vec<f32>], samples: &[f32], in_ch: usize) -> Vec<f32> {
    let out_ch = m.len();
    let frames = samples.len() / in_ch;
    let mut out = vec![0f32; frames * out_ch];
    for f in 0..frames {
        let src = &samples[f * in_ch..(f + 1) * in_ch];
        for (o, row) in m.iter().enumerate() {
            let mut v = 0f32;
            for (s, c) in src.iter().zip(row) {
                v += s * c;
            }
            out[f * out_ch + o] = v;
        }
    }
    out
}

/// Converts interleaved float audio between sample rates (and optionally into stereo),
/// giving the samples ffmpeg's `aresample` gives.
#[derive(Debug, Clone)]
pub struct Resampler {
    in_rate: u32,
    out_rate: u32,
    in_channels: usize,
    out_channels: usize,
    matrix: Option<Vec<Vec<f32>>>,
    resample_first: bool,
    pp: Option<Polyphase>,
    /// Planar unconsumed input (after the initial mirror once started).
    buf: Vec<Vec<f32>>,
    started: bool,
    /// Current phase (`c->index`, 0..phase_count once started) and fraction.
    index: i64,
    frac: i64,
    flushed: bool,
}

impl Resampler {
    /// Same channel count in and out.
    pub fn new(in_rate: u32, out_rate: u32, channels: usize) -> Result<Resampler> {
        Resampler::with_channels(in_rate, out_rate, channels, channels)
    }

    /// `out_channels` is either `in_channels` or 2 (downmix or mono upmix), for float
    /// samples and FFmpeg's default layout of `in_channels`.
    pub fn with_channels(in_rate: u32, out_rate: u32, in_channels: usize, out_channels: usize) -> Result<Resampler> {
        Resampler::with_layout(in_rate, out_rate, in_channels, 0, out_channels, false)
    }

    /// As `with_channels`, with the input's channel positions (`in_mask`, FFmpeg's channel
    /// bits in the order of the samples; 0 when unknown) and `int_output` when the mixed
    /// samples are made 16-bit, where swresample scales the mix so it can't clip.
    pub fn with_layout(in_rate: u32, out_rate: u32, in_channels: usize, in_mask: u64, out_channels: usize, int_output: bool) -> Result<Resampler> {
        ensure!(in_rate > 0 && out_rate > 0, "invalid sample rate");
        ensure!(in_channels > 0 && out_channels > 0, "invalid channel count");
        let matrix = stereo_matrix(in_channels, in_mask, out_channels, if int_output { 1.0 } else { i32::MAX as f64 })?;
        let resample_first =
            (out_channels as f64 / in_channels as f64) - 1.0 < out_rate as f64 / in_rate as f64 - 1.0;
        let pp = if in_rate != out_rate { Some(Polyphase::new(in_rate, out_rate)?) } else { None };
        let res_ch = if resample_first { in_channels } else { out_channels };
        let index = pp.as_ref().map(|p| -p.phase_count * ((p.filter_length as i64 - 1) / 2)).unwrap_or(0);
        Ok(Resampler {
            in_rate,
            out_rate,
            in_channels,
            out_channels,
            matrix,
            resample_first,
            pp,
            buf: vec![Vec::new(); res_ch],
            started: false,
            index,
            frac: 0,
            flushed: false,
        })
    }

    pub fn in_rate(&self) -> u32 {
        self.in_rate
    }

    pub fn out_rate(&self) -> u32 {
        self.out_rate
    }

    pub fn out_channels(&self) -> usize {
        self.out_channels
    }

    /// Feeds interleaved samples (`in_channels` per frame); returns the interleaved output
    /// now available.
    pub fn process(&mut self, samples: &[f32]) -> Vec<f32> {
        if self.flushed {
            return Vec::new();
        }
        let mixed;
        let input = match (&self.matrix, self.resample_first) {
            (Some(m), false) => {
                mixed = apply_matrix(m, samples, self.in_channels);
                &mixed[..]
            }
            _ => samples,
        };
        let out = if self.pp.is_none() {
            input.to_vec()
        } else {
            let ch = self.buf.len();
            let frames = input.len() / ch;
            for (c, b) in self.buf.iter_mut().enumerate() {
                b.reserve(frames);
                b.extend((0..frames).map(|f| input[f * ch + c]));
            }
            self.run()
        };
        self.post_mix(out)
    }

    /// End of input: returns the remaining output (the filter's tail, from a mirrored end).
    pub fn flush(&mut self) -> Vec<f32> {
        if self.flushed || self.pp.is_none() {
            self.flushed = true;
            return Vec::new();
        }
        self.flushed = true;
        let fl = self.pp.as_ref().unwrap().filter_length;
        let count = self.buf[0].len();
        let reflection = count.min(fl).div_ceil(2);
        for b in self.buf.iter_mut() {
            for j in 0..reflection {
                let v = b[count - j - 1];
                b.push(v);
            }
        }
        let out = self.run();
        self.post_mix(out)
    }

    fn post_mix(&self, out: Vec<f32>) -> Vec<f32> {
        match (&self.matrix, self.resample_first) {
            (Some(m), true) => apply_matrix(m, &out, self.in_channels),
            _ => out,
        }
    }

    /// Produces every output sample the buffered input allows (interleaved).
    fn run(&mut self) -> Vec<f32> {
        let p = self.pp.as_ref().unwrap();
        let fl = p.filter_length;
        if !self.started {
            if self.buf[0].len() < fl + 1 {
                return Vec::new();
            }
            // invert_initial_buffer: x[-n] = x[n] for n = 1..filter_length.
            for b in self.buf.iter_mut() {
                let mut v = Vec::with_capacity(b.len() + fl);
                for n in (1..=fl).rev() {
                    v.push(b[n]);
                }
                v.extend_from_slice(b);
                *b = v;
            }
            let mut out_idx = fl;
            while self.index < 0 {
                out_idx -= 1;
                self.index += p.phase_count;
            }
            for b in self.buf.iter_mut() {
                b.drain(..out_idx);
            }
            self.started = true;
        }
        let src_size = self.buf[0].len() as i64;
        let end_index = (1 + src_size - fl as i64) * p.phase_count;
        let dst_incr = p.dst_incr_div * p.src_incr + p.dst_incr_mod;
        let delta_frac = (end_index - self.index) * p.src_incr - self.frac;
        let n = if delta_frac <= 0 { 0 } else { ((delta_frac + dst_incr - 1) / dst_incr) as usize };
        if n == 0 {
            return Vec::new();
        }
        let linear = p.linear && (self.frac != 0 || p.dst_incr_mod != 0);
        let ch = self.buf.len();
        let mut out = vec![0f32; n * ch];
        let mut consumed = 0usize;
        let (mut new_index, mut new_frac) = (self.index, self.frac);
        for c in 0..ch {
            let (idx, fr, used) = resample_channel(p, &self.buf[c], self.index, self.frac, n, linear, &mut out, c, ch);
            new_index = idx;
            new_frac = fr;
            consumed = used;
        }
        self.index = new_index;
        self.frac = new_frac;
        for b in self.buf.iter_mut() {
            b.drain(..consumed.min(b.len()));
        }
        out
    }
}

/// `resample_common` / `resample_linear` for one channel; writes `n` samples into
/// `out[k * stride + offset]`. Returns the new index, fraction and samples consumed.
#[allow(clippy::too_many_arguments)]
fn resample_channel(
    p: &Polyphase,
    src: &[f32],
    mut index: i64,
    mut frac: i64,
    n: usize,
    linear: bool,
    out: &mut [f32],
    offset: usize,
    stride: usize,
) -> (i64, i64, usize) {
    let fl = p.filter_length;
    let mut sample_index = 0usize;
    while index >= p.phase_count {
        sample_index += 1;
        index -= p.phase_count;
    }
    let inv_src_incr = 1.0 / p.src_incr as f64;
    for k in 0..n {
        let base = p.filter_alloc * index as usize;
        let filter = &p.bank[base..base + fl];
        let s = &src[sample_index..sample_index + fl];
        let v = if linear {
            let filter2 = &p.bank[base + p.filter_alloc..base + p.filter_alloc + fl];
            let (mut val, mut v2) = (0f32, 0f32);
            for i in 0..fl {
                val += s[i] * filter[i];
                v2 += s[i] * filter2[i];
            }
            (val as f64 + (v2 - val) as f64 * inv_src_incr * frac as f64) as f32
        } else {
            let (mut val, mut val2) = (0f32, 0f32);
            let mut i = 0;
            while i + 1 < fl {
                val += s[i] * filter[i];
                val2 += s[i + 1] * filter[i + 1];
                i += 2;
            }
            if i < fl {
                val += s[i] * filter[i];
            }
            val + val2
        };
        out[k * stride + offset] = v;
        frac += p.dst_incr_mod;
        index += p.dst_incr_div;
        if frac >= p.src_incr {
            frac -= p.src_incr;
            index += 1;
        }
        while index >= p.phase_count {
            sample_index += 1;
            index -= p.phase_count;
        }
    }
    (index, frac, sample_index)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stereo_matrix_like_swresample() {
        use ch::*;
        let r = |v: f32| (v * 1e6).round() / 1e6;
        let half = r(std::f32::consts::FRAC_1_SQRT_2);
        // 5.1 into float: centre and surrounds at -3 dB, LFE dropped, nothing scaled
        let m = stereo_matrix(6, 0, 2, i32::MAX as f64).unwrap().unwrap();
        assert_eq!(m[0].iter().map(|&v| r(v)).collect::<Vec<_>>(), [1.0, 0.0, half, 0.0, half, 0.0]);
        // into 16-bit: scaled so the largest row sums to one (1 + 2 x 0.7071)
        let m = stereo_matrix(6, 0, 2, 1.0).unwrap().unwrap();
        assert_eq!(r(m[0][0]), r(1.0 / (1.0 + 2.0 * MIX_LEVEL_30DB as f32)));
        // three channels: FFmpeg's default is 2.1 (LFE dropped); AAC's 3.0 has a centre
        let m = stereo_matrix(3, 0, 2, i32::MAX as f64).unwrap().unwrap();
        assert_eq!(m[0], [1.0, 0.0, 0.0]);
        let m = stereo_matrix(3, SURROUND, 2, i32::MAX as f64).unwrap().unwrap();
        assert_eq!(r(m[0][2]), half);
        // front left/right of centre go to their side at full level
        let m = stereo_matrix(6, SURROUND | LOW_FREQUENCY | FRONT_LEFT_OF_CENTER | FRONT_RIGHT_OF_CENTER, 2, i32::MAX as f64).unwrap().unwrap();
        assert_eq!((m[0][4], m[1][5], m[0][5]), (1.0, 1.0, 0.0));
        // mono to both sides at -3 dB; a lone non-centre channel is treated as mono
        assert_eq!(r(stereo_matrix(1, FRONT_LEFT, 2, 1.0).unwrap().unwrap()[1][0]), half);
        assert_eq!(describe(SURROUND | LOW_FREQUENCY | FRONT_LEFT_OF_CENTER | FRONT_RIGHT_OF_CENTER), "FL+FR+FC+LFE+FLC+FRC");
        // an asymmetric layout is refused, as swresample refuses it
        assert!(stereo_matrix(3, STEREO | BACK_LEFT, 2, 1.0).is_err());
    }
    use crate::filter::reftool;

    fn f32s(b: &[u8]) -> Vec<f32> {
        b.as_chunks::<4>().0.iter().map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect()
    }

    fn bytes(v: &[f32]) -> Vec<u8> {
        v.iter().flat_map(|x| x.to_le_bytes()).collect()
    }

    struct Stats {
        max_err: f64,
        snr_db: f64,
    }

    fn compare(ours: &[f32], theirs: &[f32]) -> Stats {
        assert_eq!(ours.len(), theirs.len(), "sample counts differ");
        let (mut max_err, mut sig, mut noise) = (0f64, 0f64, 0f64);
        for (&a, &b) in ours.iter().zip(theirs) {
            let e = (a as f64 - b as f64).abs();
            max_err = max_err.max(e);
            sig += (b as f64) * (b as f64);
            noise += e * e;
        }
        let snr_db = if noise == 0.0 { f64::INFINITY } else { 10.0 * (sig / noise).log10() };
        Stats { max_err, snr_db }
    }

    #[test]
    fn reduce_matches_ffmpeg_cases() {
        assert_eq!(av_reduce(48000, 44100, i32::MAX as i64), (160, 147, true));
        assert_eq!(av_reduce(48000, 44100 * 160, (i32::MAX / 2) as i64), (1, 147, true));
        assert!((bessel_i0(1.0) - 1.2660658777520082).abs() < 1e-14);
    }

    /// Noise generated by ffmpeg, resampled by ffmpeg's aresample and by us, in chunks.
    #[test]
    fn resample_matches_ffmpeg() {
        let Some(ff) = reftool::ffmpeg() else { return };
        let cases: [(u32, u32, usize, usize, &str); 8] = [
            (44100, 48000, 2, 2, "anoisesrc=a=0.5:c=pink"),
            (48000, 44100, 2, 2, "anoisesrc=a=0.5:c=white"),
            (22050, 48000, 1, 1, "sine=f=1000"),
            (96000, 48000, 2, 2, "anoisesrc=a=0.5"),
            (44100, 48000, 6, 6, "anoisesrc=a=0.4"),
            (32000, 44100, 2, 2, "sine=f=440"),
            (44100, 48000, 6, 2, "anoisesrc=a=0.4"),
            (48000, 48000, 8, 2, "anoisesrc=a=0.3"),
        ];
        for (in_rate, out_rate, in_ch, out_ch, src) in cases {
            // Generate the input with ffmpeg (multichannel via amerge-free channel copies).
            let lavfi = format!("{src}:r={in_rate}:d=1.7");
            let mono = f32s(&ff.run(&["-f", "lavfi", "-i", &lavfi, "-f", "f32le", "-ac", "1", "-"]));
            let frames = mono.len();
            let mut input = vec![0f32; frames * in_ch];
            for f in 0..frames {
                for c in 0..in_ch {
                    // Decorrelate the channels a little.
                    let g = mono[(f + c * 37) % frames];
                    input[f * in_ch + c] = g * (1.0 - c as f32 * 0.07);
                }
            }
            let inp = ff.file("in.f32", &bytes(&input));
            let (ir, ic) = (in_rate.to_string(), in_ch.to_string());
            let af = format!("aresample={out_rate}");
            let oc = out_ch.to_string();
            let mut args = vec!["-f", "f32le", "-ar", &ir, "-ac", &ic, "-i", &inp, "-af", &af];
            if out_ch != in_ch {
                args.extend(["-ac", &oc]);
            }
            args.extend(["-f", "f32le", "-"]);
            let theirs = f32s(&ff.run(&args));

            let mut r = Resampler::with_channels(in_rate, out_rate, in_ch, out_ch).unwrap();
            let mut ours = Vec::new();
            // Uneven chunks, like decoded frames.
            let mut pos = 0;
            let mut k = 0;
            while pos < frames {
                let n = [1024, 333, 4096, 7, 1152][k % 5].min(frames - pos);
                ours.extend(r.process(&input[pos * in_ch..(pos + n) * in_ch]));
                pos += n;
                k += 1;
            }
            ours.extend(r.flush());
            let s = compare(&ours, &theirs);
            eprintln!(
                "aresample {in_rate} -> {out_rate}, {in_ch} -> {out_ch} ch: {} samples, max abs err {:.3e}, SNR {:.1} dB",
                theirs.len(),
                s.max_err,
                s.snr_db
            );
            assert!(s.max_err < 1e-4, "max error {}", s.max_err);
        }
    }

    #[test]
    fn downmix_51() {
        let m = default_matrix(6, 2).unwrap().unwrap();
        let k = std::f32::consts::FRAC_1_SQRT_2;
        assert_eq!(m[0], vec![1.0, 0.0, k, 0.0, k, 0.0]);
        assert_eq!(m[1], vec![0.0, 1.0, k, 0.0, 0.0, k]);
    }
}
