//! Window shapes and the forward MDCT of the AAC encoder.
//!
//! Follows FFmpeg n9.1 libavcodec/kbdwin.c (Kaiser-Bessel-derived windows),
//! libavcodec/sinewin_tablegen.h (sine windows), libavutil/mathematics.c (av_bessel_i0) and the
//! definition of libavutil/tx's float MDCT (`ff_tx_mdct_naive_fwd`, scale 32768). The MDCT itself
//! is a plain fold + DCT-IV via a half-length complex FFT in double precision, which gives the
//! same coefficients as FFmpeg's within float rounding (not bit-identical: FFmpeg's FFT order of
//! operations differs). Rust port of FFmpeg (LGPL-2.1-or-later), see NOTICE.

use std::f64::consts::PI;

/// Modified Bessel function of the first kind, order zero (av_bessel_i0).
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
    fn eval_poly(c: &[f64], x: f64) -> f64 {
        let mut sum = c[c.len() - 1];
        for i in (0..c.len() - 1).rev() {
            sum *= x;
            sum += c[i];
        }
        sum
    }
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
        let factor = x.exp() / x.sqrt();
        factor * r
    }
}

/// Kaiser-Bessel-derived window of `n` points (ff_kbd_window_init).
pub(crate) fn kbd_window(alpha: f32, n: usize) -> Vec<f32> {
    let mut out = vec![0.0f32; n];
    let alpha = alpha as f64;
    let alpha2 = 4.0 * (alpha * PI / n as f64) * (alpha * PI / n as f64);
    let mut temp = vec![0.0f64; n / 2 + 1];
    let mut scale = 0.0f64;
    for (i, t) in temp.iter_mut().enumerate() {
        let tmp = (i * (n - i)) as f64 * alpha2;
        *t = bessel_i0(tmp.sqrt());
        scale += *t * (1 + (i != 0 && i < n / 2) as i32) as f64;
    }
    let scale = 1.0 / (scale + 1.0);
    let mut sum = 0.0f64;
    let mut i = 0;
    while i <= n / 2 {
        sum += temp[i];
        out[i] = (sum * scale).sqrt() as f32;
        i += 1;
    }
    while i < n {
        sum += temp[n - i];
        out[i] = (sum * scale).sqrt() as f32;
        i += 1;
    }
    out
}

/// Sine window of `n` points (ff_sine_window_init).
pub(crate) fn sine_window(n: usize) -> Vec<f32> {
    (0..n).map(|i| (((i as f64 + 0.5) * (PI / (2.0 * n as f64))) as f32).sin()).collect()
}

/// Forward MDCT: `n` coefficients from `2n` samples,
/// `out[k] = scale * sum_j in[j] * cos(pi/(4n) * (2j + 1 + n) * (2k + 1))`.
pub(crate) struct Mdct {
    n: usize,
    scale: f64,
    /// Pre-twiddle exp(-i*pi*(m + 1/4)/n), m < n/2.
    pre: Vec<(f64, f64)>,
    /// Post-twiddle exp(-i*pi*m/n), m < n/2.
    post: Vec<(f64, f64)>,
    /// FFT twiddles exp(-2*pi*i*k/(n/2)), k < n/4.
    tw: Vec<(f64, f64)>,
    bitrev: Vec<usize>,
    buf: Vec<(f64, f64)>,
    fold: Vec<f64>,
}

impl Mdct {
    pub(crate) fn new(n: usize, scale: f64) -> Mdct {
        assert!(n.is_power_of_two() && n >= 8);
        let h = n / 2;
        let pre = (0..h)
            .map(|m| {
                let a = -PI * (m as f64 + 0.25) / n as f64;
                (a.cos(), a.sin())
            })
            .collect();
        let post = (0..h)
            .map(|m| {
                let a = -PI * m as f64 / n as f64;
                (a.cos(), a.sin())
            })
            .collect();
        let tw = (0..h / 2)
            .map(|k| {
                let a = -2.0 * PI * k as f64 / h as f64;
                (a.cos(), a.sin())
            })
            .collect();
        let bits = h.trailing_zeros();
        let bitrev = (0..h).map(|i| i.reverse_bits() >> (usize::BITS - bits)).collect();
        Mdct { n, scale, pre, post, tw, bitrev, buf: vec![(0.0, 0.0); h], fold: vec![0.0; n] }
    }

    pub(crate) fn forward(&mut self, input: &[f32], out: &mut [f32]) {
        let n = self.n;
        let h = n / 2;
        debug_assert!(input.len() >= 2 * n && out.len() >= n);
        // Fold the 2n inputs (quarters a b c d) into the DCT-IV input (-c_r - d, a - b_r).
        for i in 0..h {
            self.fold[i] = -(input[3 * h - 1 - i] as f64) - input[3 * h + i] as f64;
            self.fold[h + i] = input[i] as f64 - input[2 * h - 1 - i] as f64;
        }
        // DCT-IV through an n/2-point complex FFT.
        for m in 0..h {
            let re = self.fold[2 * m];
            let im = self.fold[n - 1 - 2 * m];
            let (c, s) = self.pre[m];
            self.buf[self.bitrev[m]] = (re * c - im * s, re * s + im * c);
        }
        let mut len = 2;
        while len <= h {
            let half = len / 2;
            let step = h / len;
            let mut start = 0;
            while start < h {
                for k in 0..half {
                    let (wr, wi) = self.tw[k * step];
                    let (ar, ai) = self.buf[start + k];
                    let (br, bi) = self.buf[start + k + half];
                    let tr = br * wr - bi * wi;
                    let ti = br * wi + bi * wr;
                    self.buf[start + k] = (ar + tr, ai + ti);
                    self.buf[start + k + half] = (ar - tr, ai - ti);
                }
                start += len;
            }
            len <<= 1;
        }
        for m in 0..h {
            let (vr, vi) = self.buf[m];
            let (c, s) = self.post[m];
            let yr = vr * c - vi * s;
            let yi = vr * s + vi * c;
            out[2 * m] = (yr * self.scale) as f32;
            out[n - 1 - 2 * m] = (-yi * self.scale) as f32;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mdct_matches_definition() {
        for n in [16usize, 128, 1024] {
            let input: Vec<f32> = (0..2 * n).map(|i| ((i * 7919 % 1000) as f32 / 500.0 - 1.0) * 0.5).collect();
            let mut m = Mdct::new(n, 32768.0);
            let mut out = vec![0.0f32; n];
            m.forward(&input, &mut out);
            let phase = PI / (4.0 * n as f64);
            let mut maxerr = 0.0f64;
            let mut maxval = 0.0f64;
            for k in 0..n {
                let mut sum = 0.0f64;
                for (j, x) in input.iter().enumerate() {
                    let a = ((2 * j + 1 + n) * (2 * k + 1)) as f64;
                    sum += *x as f64 * (a * phase).cos();
                }
                sum *= 32768.0;
                maxerr = maxerr.max((sum - out[k] as f64).abs());
                maxval = maxval.max(sum.abs());
            }
            assert!(maxerr <= maxval * 1e-6, "n={n} err {maxerr} of {maxval}");
        }
    }

    #[test]
    fn windows_are_power_complementary() {
        for (w, n) in [(kbd_window(4.0, 1024), 1024), (kbd_window(6.0, 128), 128), (sine_window(1024), 1024)] {
            for i in 0..n / 2 {
                let s = w[i] * w[i] + w[n - 1 - i] * w[n - 1 - i];
                assert!((s - 1.0).abs() < 1e-5, "{s}");
            }
        }
    }
}
