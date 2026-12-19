//! The frame rate FFmpeg takes an MP4 or MOV for (`av_guess_frame_rate`) when its pictures do not
//! all last as long: not their average, but the rate they are made in.
//!
//! Rust port of FFmpeg (LGPL-2.1-or-later), see NOTICE: `ff_rfps_add_frame`,
//! `ff_rfps_calculate` and `avformat_find_stream_info` of libavformat/demux.c,
//! `av_guess_frame_rate` of libavformat/avformat.c, `mov_read_header` of libavformat/mov.c.

use crate::types::Rational;

/// `get_std_framerate`, in 1/12012.
fn standard(i: usize) -> i64 {
    match i {
        0..360 => (i as i64 + 1) * 1001,
        360..390 => (i as i64 - 360 + 31) * 1001 * 12,
        390..393 => [80, 120, 240][i - 390] * 1001 * 12,
        _ => [24, 30, 60, 12, 15, 48][i - 393] * 1000 * 12,
    }
}
const STANDARDS: usize = 399;

fn gcd(a: i64, b: i64) -> i64 {
    if b == 0 { a.abs() } else { gcd(b, a % b) }
}

fn reduced(num: i64, den: i64) -> Rational {
    let g = gcd(num, den).max(1);
    Rational::new(num / g, den / g)
}

/// The steps between decoding times seen so far (`FFStreamInfo`).
struct Steps {
    tb: Rational,
    last: Option<i64>,
    count: i64,
    sum: i64,
    gcd: i64,
    /// For each half step and standard rate: the sum of the errors, and of their squares.
    error: [[[f64; 2]; STANDARDS]; 2],
}

impl Steps {
    fn new(tb: Rational, gcd: i64) -> Steps {
        Steps { tb, last: None, count: 0, sum: 0, gcd, error: [[[0.0; 2]; STANDARDS]; 2] }
    }

    fn add(&mut self, ts: i64) {
        let Some(last) = self.last.replace(ts) else { return };
        if ts <= last {
            return;
        }
        let (dts, step) = (ts as f64 * self.tb.as_f64(), ts.saturating_sub(last));
        for i in 0..STANDARDS {
            if self.error[0][i][1] < 1e10 {
                let at = dts * standard(i) as f64 / (1001.0 * 12.0);
                for (j, half) in [0.0, 0.5].into_iter().enumerate() {
                    let off = at - (at + half).round_ties_even() + half;
                    self.error[j][i][0] += off;
                    self.error[j][i][1] += off * off;
                }
            }
        }
        self.count += 1;
        self.sum = self.sum.saturating_add(step);
        if self.count % 10 == 0 {
            for i in 0..STANDARDS {
                if self.error[0][i][1] < 1e10 && self.spread(0, i) > 0.04 && self.spread(1, i) > 0.04 {
                    (self.error[0][i][1], self.error[1][i][1]) = (2e10, 2e10);
                }
            }
        }
        if self.count > 3 {
            self.gcd = gcd(self.gcd, step);
        }
    }

    fn spread(&self, j: usize, i: usize) -> f64 {
        let [sum, squares] = self.error[j][i];
        let a = sum / self.count as f64;
        squares / self.count as f64 - a * a
    }

    /// `ff_rfps_calculate`; `seen` is how long the packets looked at last.
    fn rate(&self, seen: i64) -> Option<Rational> {
        let (num, den) = (self.tb.num.max(1), self.tb.den);
        let mut rate = None;
        if self.count > 15 && self.gcd > (den / (500 * num)).max(1) && self.gcd < i64::MAX / num {
            rate = Some(reduced(den, num * self.gcd));
        }
        if self.count > 1 && rate.is_none() {
            let (mut best, mut least) = (0, 0.01);
            for j in 0..STANDARDS {
                let s = standard(j) as f64;
                if if seen != 0 { seen as f64 * self.tb.as_f64() < 1001.0 * 11.5 / s } else { standard(j) < 1001 * 12 } {
                    continue;
                }
                if self.tb.as_f64() * self.sum as f64 / (self.count as f64) < 1001.0 * 12.0 * 0.8 / s {
                    continue;
                }
                for k in 0..2 {
                    let e = self.spread(k, j);
                    if e < least && least > 1e-9 {
                        (least, best) = (e, standard(j));
                    }
                }
            }
            if best != 0 && (best as f64 / 12012.0) < 1.01 * den as f64 / num as f64 {
                rate = Some(reduced(best, 12012));
            }
        }
        rate
    }
}

/// What the file says of a track's pictures.
pub struct Track<'a> {
    pub tb: Rational,
    /// The decoding times as stored, without the edit list.
    pub stored: &'a [i64],
    /// Decoding time and length of the packets, with it.
    pub packets: &'a [(i64, i64)],
    pub average: Rational,
    /// The rate in the stream's own header; for H.264 one that is twice this in fields.
    pub codec: Option<Rational>,
    pub h264: bool,
    /// H.264 and HEVC: the packets' times are looked at whatever the time base.
    pub unreliable: bool,
}

/// FFmpeg's `r_frame_rate`: the rate a track's pictures are made in.
pub fn made(t: &Track) -> Rational {
    let unreliable = t.unreliable || t.tb.den >= 101 * t.tb.num || t.tb.den < 5 * t.tb.num;
    let steady = t.packets.iter().rev().skip(1).all(|p| p.1 == t.packets[0].1);
    let mut rate = match t.packets.first() {
        Some(&(_, d)) if steady && d > 0 => Some(reduced(t.tb.den, t.tb.num * d)),
        _ => None,
    };
    if rate.is_none() && unreliable {
        let mut s = Steps::new(t.tb, 0);
        t.stored.iter().take(99).for_each(|ts| s.add(*ts));
        rate = s.rate(0);
        if rate.is_none() {
            let wanted = if t.tb.as_f64() > 0.0005 { 40 } else { 20 };
            let (mut s, mut seen) = (Steps::new(t.tb, s.gcd), 0i64);
            for (n, (ts, d)) in t.packets.iter().enumerate() {
                if s.count >= wanted {
                    break;
                }
                if n > 1 {
                    seen = seen.saturating_add((*d).max(0));
                }
                s.add(*ts);
            }
            rate = s.rate(seen);
        }
    }
    rate.unwrap_or_else(|| {
        let of_codec = t.codec.filter(|c| c.num > 0 && c.den > 0).map(|c| if t.h264 { Rational::new(c.num * 2, c.den) } else { c });
        match of_codec {
            Some(c) if c.as_f64() <= t.tb.den as f64 / t.tb.num as f64 => reduced(c.num, c.den),
            _ => reduced(t.tb.den, t.tb.num),
        }
    })
}

/// The same for a file without an index to look into: when its packets are decoded, and how long
/// they last (in an AVI, one tick). `all`: an MPEG stream, which has no header to say what
/// streams there are, so FFmpeg looks on (`AVFMTCTX_NOHEADER`) for as long as it analyzes, and
/// the steps it counts don't end it: the caller gives what that is.
#[cfg(feature = "worker")]
pub fn of_stream(tb: Rational, at: impl Iterator<Item = (i64, i64)>, all: bool) -> Option<Rational> {
    let (mut s, mut seen) = (Steps::new(tb, 0), 0);
    let wanted = if all { i64::MAX } else if tb.as_f64() > 0.0005 { 40 } else { 20 };
    for (n, (t, d)) in at.enumerate() {
        if s.count >= wanted {
            break;
        }
        seen += if n > 1 { d } else { 0 };
        s.add(t);
    }
    s.rate(seen)
}

/// `av_guess_frame_rate` of a track.
pub fn guess(t: &Track) -> Rational {
    let codec = t.codec.filter(|c| c.num > 0 && c.den > 0);
    let mut rate = made(t);
    let average = t.average.as_f64();
    if average > 0.0 && average < 70.0 && rate.as_f64() > 210.0 {
        rate = t.average;
    }
    if t.h264
        && let Some(c) = codec
        && c.as_f64() < rate.as_f64() * 0.7
        && (1.0 - average / rate.as_f64()).abs() > 0.1
    {
        rate = c;
    }
    rate
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rate(steps: impl Iterator<Item = i64>, tb: i64) -> Rational {
        let mut at = 0;
        let packets: Vec<(i64, i64)> = steps.map(|d| {
            at += d;
            (at - d, d)
        }).collect();
        let stored: Vec<i64> = packets.iter().map(|p| p.0).collect();
        let average = reduced(packets.len() as i64 * tb, at);
        guess(&Track { tb: Rational::new(1, tb), stored: &stored, packets: &packets, average, codec: None, h264: false, unreliable: true })
    }

    #[test]
    fn the_rate_pictures_are_made_in() {
        assert_eq!(rate((0..75).map(|_| 512), 12800), Rational::new(25, 1));
        assert_eq!(rate((0..75).map(|_| 1001), 30000), Rational::new(30000, 1001));
        // A picture missing here and there.
        assert_eq!(rate((0..75).map(|i| if i % 7 == 3 { 1024 } else { 512 }), 12800), Rational::new(25, 1));
        // 30 a second in milliseconds.
        assert_eq!(rate((0..75).map(|i| if i % 3 == 0 { 34 } else { 33 }), 1000), Rational::new(30, 1));
        // No rate at all: the average.
        let wild = rate((0..75).map(|i| 311 + (i * i * 7919) % 977), 12800);
        assert!(wild.as_f64() < 70.0, "{wild:?}");
    }
}
